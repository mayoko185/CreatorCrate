// Node.js reference for the native authentication service's differential
// qualification (NAA-WP3, native/creatorcrate-native/src/authentication).
// From the repository root:
//
//   node tests/native-qualification/authentication-reference.mjs generate <dir>
//   node tests/native-qualification/authentication-reference.mjs verify <dir>
//
// `generate` writes <dir>/reference.json from the outgoing implementation's
// own modules (src/auth/password-hash.js, credential-provider.js,
// login-throttle.js, session-token.js, auth-state.js, src/middleware/csrf.js)
// and node:crypto: username normalization and grammar, the per-code-point
// lowercase mapping and whitespace set, new-password validation, UTF-8 and
// Base64 conversions, Node-generated and historical encoded credentials with
// verifyPassword's verdicts, scrypt parameter acceptance under the 64 MiB
// maxmem, session-token and CSRF HMACs, HKDF over the decoded pepper, client
// addresses and a replayed throttle script. Strings are recorded as arrays of
// UTF-16 code units, so unpaired surrogates survive JSON.
// The native test (`--ignored differential`) reads it through
// CREATORCRATE_AUTH_REFERENCE and writes <dir>/native-hashes.json; `verify`
// then checks with verifyPassword that Node accepts every native hash for
// its password and refuses it for another. Output stays within <dir>; the
// printed summary is bounded.
import crypto from 'node:crypto';
import fs from 'node:fs';
import net from 'node:net';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
const load = (p) => import(pathToFileURL(path.join(root, p)).href);
const { hashPassword, verifyPassword, isValidPasswordHash } = await load('src/auth/password-hash.js');
const { normalizeUsername, validateUsername, validateNewPassword } = await load('src/auth/credential-provider.js');
const { LoginThrottler, getClientAddress } = await load('src/auth/login-throttle.js');
const { generateSessionToken, hashSessionToken } = await load('src/auth/session-token.js');
const { generateSessionSecret } = await load('src/auth/auth-state.js');
const { deriveCsrfToken, generateCsrfSecret, deriveDisabledModeCsrfToken } = await load('src/middleware/csrf.js');

const [, , mode, outArg] = process.argv;
if (!['generate', 'verify'].includes(mode) || !outArg) {
  console.error('usage: authentication-reference.mjs generate|verify <dir>');
  process.exit(2);
}
const out = path.resolve(outArg);

const units = (s) => Array.from({ length: s.length }, (_, i) => s.charCodeAt(i));
const text = (u) => String.fromCharCode(...u);
// A credential input: a string's units, or the kind of a non-string value.
const input = (v) => (typeof v === 'string' ? { units: units(v) } : { kind: v === undefined ? 'absent' : 'other' });
const MAX_MEM = 64 * 1024 * 1024;

function generate() {
  if (fs.existsSync(out)) throw new Error(`${out} exists`);
  fs.mkdirSync(out, { recursive: true });
  const ref = { node: process.version };

  // Usernames.
  const ws = '\t\n\v\f\r         　﻿';
  const names = [
    'operator', 'Operator.One', '  ADMIN  ', 'a', 'ab', 'abc', 'a'.repeat(64), 'a'.repeat(65), 'a-b', '-ab', 'ab-',
    'a_b.c-d', 'a..b', 'a b', 'Kelvin', 'straße', 'İstanbul', 'ΑΣ', 'Σ', 'OΣΣ',
    'xΣ\ud800', 'Σ\ud800Σ', 'ab\ud800', '\udc00ab', '𐐀bc', 'École', '\u0085abc\u0085',
    '᠎abc', 'abc​', `${ws}abc${ws}`, 'ABĊ', 'İi', '', '   ', 'abc\u0000', 'ＡＢＣ',
  ];
  ref.usernames = [...names.map((n) => ({ input: input(n), normalized: units(normalizeUsername(n)), valid: validateUsername(n) })),
    { input: input(undefined), normalized: units(normalizeUsername(undefined)), valid: validateUsername(undefined) },
    { input: input(['a']), normalized: units(normalizeUsername(['a'])), valid: validateUsername(['a']) }];

  // Lowercase of every scalar value and the whitespace set.
  const lines = [];
  for (let cp = 0; cp <= 0x10ffff; cp++) {
    if (cp >= 0xd800 && cp <= 0xdfff) continue;
    const s = String.fromCodePoint(cp);
    const lower = s.toLowerCase();
    if (lower !== s) lines.push(`${cp.toString(16)}:${Array.from(lower, (c) => c.codePointAt(0).toString(16)).join(' ')}\n`);
  }
  ref.lowercase = { count: lines.length, sha256: crypto.createHash('sha256').update(lines.join('')).digest('hex') };
  const whitespace = [];
  for (let u = 0; u <= 0xffff; u++) {
    const c = String.fromCharCode(u);
    const trimmed = c.trim() === '';
    if (trimmed !== /^\s$/.test(c)) throw new Error(`trim and \\s disagree at ${u}`);
    if (trimmed) whitespace.push(u);
  }
  ref.whitespace = whitespace;

  // New-password validation.
  const code = (m) => (m.includes('at least') ? 'TooShort' : m.includes('whitespace') ? 'EdgeWhitespace' : 'Mismatch');
  const pw = [
    ['correct horse battery', 'correct horse battery'], ['short', 'short'], ['elevenchars', 'elevenchars'],
    ['twelve chars', 'twelve chars'], [' leading space', ' leading space'], ['trailing tab\t', 'trailing tab\t'],
    [' nbsp-leading!', ' nbsp-leading!'], ['\u0085next-line-char', '\u0085next-line-char'],
    ['😀'.repeat(6), '😀'.repeat(6)], ['😀'.repeat(5) + 'a', '😀'.repeat(5) + 'a'],
    ['lone\ud800surrogate', 'lone\ud800surrogate'], ['lone\ud800surrogate', 'lone\udc00surrogate'],
    ['café café café', 'café café café'], ['mismatched password', 'mismatched passwore'],
    [undefined, undefined], [undefined, 'something long enough'], [['array'], ['array']], ['﻿bom-leading-pw', '﻿bom-leading-pw'],
  ];
  ref.passwords = pw.map(([p, c]) => ({ password: input(p), confirmation: input(c), problems: validateNewPassword(p, c).map(code) }));

  // UTF-8 and Base64 conversions.
  const strings = ['plain', 'café', '€', '😀', 'a\ud800b', '\udc00', '\ud800\ud800', '􏿿', '\u0000'];
  ref.utf8 = strings.map((s) => ({ units: units(s), hex: Buffer.from(s, 'utf8').toString('hex') }));
  const b64 = [
    'QUJD', 'QUJDRA==', 'QUJDRA', 'QUJDRA=', 'QUJDREU', 'QUJDREU=', 'Q', 'QQ', 'QQ=', 'QQ==', 'Q===', '====', '', '!!!!', 'QU JD\nRA==',
    'QUJD=REVG', 'Pz8_', '-_-_', '+/+/', 'Pz8/Pz8-', 'ŁUJD', 'QUJDÁ', 'ÁUJD', 'QUJĀ', 'Q\tU\rJ\fD', 'QUJDRA==QUJD',
    'QUJDRAA', 'QUJDR', 'QUJDRA=A', 'QUJDRAAA=', `${'QUJD'.repeat(1200)}RA=`, 'Ł', 'QQ==ÿ',
  ];
  ref.base64 = b64.map((s) => ({ units: units(s), hex: Buffer.from(s, 'base64').toString('hex') }));

  // Encoded credentials and verifyPassword's verdicts.
  const hashes = [];
  const passwords = ['correct horse battery staple', '😀😀 emoji pass', 'lone\ud800surrogate pw', 'café au lait 12', ' padded password '];
  const others = ['correct horse battery stapler', 'lone\udc00surrogate pw', 'café au lait 12', 'padded password'];
  for (const p of passwords) {
    const encoded = hashPassword(p);
    hashes.push({ encoded, password: input(p), node: verifyPassword(p, encoded), writer: true });
    for (const o of others) hashes.push({ encoded, password: input(o), node: verifyPassword(o, encoded) });
  }
  const historical = [
    [1024, 1, 1, 8, 32], [16, 1, 1, 0, 64], [16, 1, 1, 16, 1], [2, 1, 1, 16, 16], [16384, 8, 1, 16, 64], [32768, 8, 1, 32, 64],
    [16384, 8, 2, 16, 64], [65536, 7, 1, 16, 48], [131072, 3, 1, 16, 32], [1024, 2, 64, 16, 64], [32768, 1, 1, 16, 33],
    [16, 3, 5, 3, 7], [256, 16, 1, 64, 128], [512, 8, 8, 16, 100], [8, 1, 1000, 16, 64],
  ];
  for (const [N, r, p, saltLen, keyLen] of historical) {
    const salt = crypto.randomBytes(saltLen);
    const pass = passwords[hashes.length % passwords.length];
    const key = crypto.scryptSync(pass, salt, keyLen, { N, r, p, maxmem: MAX_MEM });
    // An empty salt cannot be written in the accepted form; a non-empty
    // field that decodes to nothing ('!') stands for it.
    const encoded = ['scrypt', N, r, p, saltLen ? salt.toString('base64') : '!', key.toString('base64')].join('$');
    hashes.push({ encoded, password: input(pass), node: verifyPassword(pass, encoded) });
    hashes.push({ encoded, password: input(`${pass}x`), node: verifyPassword(`${pass}x`, encoded) });
    // Unpadded, URL-alphabet and whitespace-laden forms of the same fields.
    const variants = [
      encoded.replace(/=+$/, ''),
      ['scrypt', N, r, p, saltLen ? salt.toString('base64url') : '!', key.toString('base64url')].join('$'),
      ['scrypt', N, r, p, saltLen ? ` ${salt.toString('base64')}\n` : '!', key.toString('base64').replace(/(.{4})/g, '$1 ')].join('$'),
    ];
    for (const v of variants) hashes.push({ encoded: v, password: input(pass), node: verifyPassword(pass, v) });
  }
  const sample = hashes[0].encoded.split('$');
  const malformed = [
    'scrypt$16$1$1$AAAA$!!!!', 'scrypt$16$1$1$AAAA$====', 'scrypt$16$1$1$AAAA$Q', 'scrypt$16$1$1$AAAA$QQ', 'scrypt$3$1$1$AAAA$!!!!',
    'scrypt$16$1$1$!!$QUJD', `Scrypt$${sample.slice(1).join('$')}`, `scrypt$016384$8$1$${sample[4]}$${sample[5]}`,
    `scrypt$16384$8$1$${sample[4]}`, `${hashes[0].encoded}$extra`, `scrypt$16384$8$1$$${sample[5]}`, `scrypt$16384$8$1$${sample[4]}$`,
    `scrypt$16384.0$8$1$${sample[4]}$${sample[5]}`, `scrypt$+16384$8$1$${sample[4]}$${sample[5]}`, `scrypt$16384$8$0$${sample[4]}$${sample[5]}`,
    `scrypt$65536$1$1$${sample[4]}$${sample[5]}`, `scrypt$32768$1$1$${sample[4]}$${sample[5]}`, `scrypt$131072$4$1$${sample[4]}$${sample[5]}`,
    `scrypt$65536$8$1$${sample[4]}$${sample[5]}`, `scrypt$4294967296$8$1$${sample[4]}$${sample[5]}`,
    `scrypt$16384$4294967296$1$${sample[4]}$${sample[5]}`, `scrypt$16384$8$99999999999999999999999$${sample[4]}$${sample[5]}`,
    `scrypt$16000$8$1$${sample[4]}$${sample[5]}`, `scrypt$1$8$1$${sample[4]}$${sample[5]}`,
    `scrypt$16384$8$1$Ł${sample[4].slice(1)}$${sample[5]}`, ` ${hashes[0].encoded}`,
  ];
  for (const m of malformed) {
    for (const p of [passwords[0], 'anything at all']) hashes.push({ encoded: m, password: input(p), node: verifyPassword(p, m) });
  }
  hashes.push({ encoded: hashes[0].encoded, password: input(undefined), node: verifyPassword(undefined, hashes[0].encoded) });
  for (const h of hashes) {
    const fields = h.encoded.split('$');
    h.zeroKey = isValidPasswordHash(h.encoded) && Buffer.from(fields[5], 'base64').length === 0;
    h.valid = isValidPasswordHash(h.encoded);
  }
  ref.hashes = hashes;

  // scrypt parameter acceptance under the outgoing maxmem.
  const Ns = [1, 2, 3, 4, 8, 1024, 16384, 32768, 65536, 131072, 262144, 524288, 2 ** 20, 2 ** 31, 2 ** 32 - 1, 2 ** 32];
  const rs = [1, 2, 3, 4, 7, 8, 16, 64, 1024, 2 ** 16, 2 ** 20, 2 ** 30, 2 ** 32 - 1, 2 ** 32];
  // Accepted combinations are derived in full, so large p values appear only
  // where OpenSSL refuses them before deriving.
  const ps = [1, 2, 3, 16, 2 ** 30 - 1, 2 ** 30, 2 ** 32 - 1, 2 ** 32];
  ref.params = [];
  for (const N of Ns) for (const r of rs) for (const p of ps) {
    let accepted;
    try { crypto.scryptSync('x', 's', 1, { N, r, p, maxmem: MAX_MEM }); accepted = true; } catch { accepted = false; }
    ref.params.push({ n: N, r, p, accepted });
  }

  // HMAC, HKDF and secret encodings.
  const pepper = '0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0';
  const secret = generateSessionSecret();
  const tokens = [generateSessionToken(), generateSessionToken(), 'fixed-token', 'été'];
  ref.sessionIds = tokens.map((t) => ({ token: t, secret, id: hashSessionToken(t, secret) }));
  const csrfSecrets = [generateCsrfSecret(), 'fixed-csrf-secret'];
  ref.csrf = csrfSecrets.map((s) => ({ secret: s, token: deriveCsrfToken(s) }));
  ref.disabledCsrf = [{ pepper, visitor: 'visitor-secret', token: deriveDisabledModeCsrfToken(pepper, 'visitor-secret') }];
  const infos = ['creatorcrate/creation-operation/ticket-mac/v1', 'creatorcrate/creation-operation/installation-id/v1'];
  ref.hkdf = infos.map((info, i) => ({
    pepper, salt: 'creatorcrate.creation-operations', info, length: i ? 16 : 32,
    hex: Buffer.from(crypto.hkdfSync('sha256', Buffer.from(pepper, 'hex'), Buffer.from('creatorcrate.creation-operations', 'utf8'), Buffer.from(info, 'utf8'), i ? 16 : 32)).toString('hex'),
  }));
  ref.formats = { sessionToken: generateSessionToken(), csrfSecret: generateCsrfSecret(), sessionSecret: generateSessionSecret() };

  // Client addresses and net.isIP.
  const ips = ['1.2.3.4', '01.2.3.4', '256.1.1.1', '1.2.3', '::1', '::', '::ffff:1.2.3.4', '1:2:3:4:5:6:7:8', '1:2:3:4:5:6:7:8:9',
    '1::2::3', ':1::', '1:2:3:4:5:6:1.2.3.4', '1::1.2.3.4', '1:2:3:4:5:6:7::', '::1:2:3:4:5:6:7', '1:2:3:4:5:6:7::1.2.3.4',
    'fe80::1%eth0', 'fe80::1%', 'fe80::1%a_b', 'FE80::ABCD', '12345::', '1.2.3.4%eth0', ' 1.2.3.4', 'localhost', '', '::ffff:01.2.3.4',
    '1:2:3:4:5::1.2.3.4', '1:2:3:4:5:6::1.2.3.4', '::1.2.3.4', ':::', '1:::2', 'a:b:c:d:e:f:a:b%zone.1-2:x'];
  ref.isIP = ips.map((t) => ({ text: t, ip: net.isIP(t) !== 0 }));
  const reqs = [
    [undefined, '1.2.3.4', undefined, false], [undefined, '::ffff:10.0.0.1', undefined, false], ['9.9.9.9, 1.1.1.1', '1.2.3.4', undefined, true],
    ['9.9.9.9, 1.1.1.1', '1.2.3.4', undefined, false], ['garbage, 9.9.9.9', '1.2.3.4', undefined, true], [' 9.9.9.9 ', '1.2.3.4', undefined, true],
    [undefined, undefined, '5.6.7.8', false], [undefined, '', '5.6.7.8', false], [undefined, undefined, undefined, false],
    [undefined, 'not-an-ip', undefined, false], ['::ffff:9.9.9.9', '1.2.3.4', undefined, true], [undefined, ' ::1 ', undefined, false],
  ];
  ref.addresses = reqs.map(([forwarded, socket, ip, trustProxy]) => ({
    forwarded: forwarded ?? null, socket: socket ?? null, ip: ip ?? null, trustProxy,
    address: getClientAddress({ headers: forwarded === undefined ? {} : { 'x-forwarded-for': forwarded }, socket: { remoteAddress: socket }, ip }, { trustProxy }),
  }));

  // A replayed throttle script, as the login route orders its calls.
  let now = 1_700_000_000_000;
  const throttler = new LoginThrottler({ now: () => now });
  const steps = [];
  const attempt = (username, address, outcome) => {
    const check = throttler.check(username, address);
    if (!check.limited) {
      if (outcome === 'fail') throttler.recordFailure(username, address);
      else throttler.recordSuccess(username, address);
    }
    steps.push({ t: now, username: input(username), address, outcome, limited: check.limited, retryAfterMs: check.retryAfterMs ?? null, size: throttler.size() });
  };
  for (let i = 0; i < 7; i++) { attempt('Operator', '1.2.3.4', 'fail'); now += 500; attempt(' operator ', '1.2.3.4', 'fail'); now += 31_000; }
  attempt('operator', '::ffff:1.2.3.4', 'fail');
  now += 31_000; attempt('operator', '1.2.3.4', 'success'); attempt('operator', '1.2.3.4', 'fail');
  attempt(undefined, 'garbage', 'fail'); attempt('', 'unknown', 'fail');
  for (let i = 0; i < 520; i++) attempt(`user${i}`, '10.0.0.1', 'fail');
  now += 1; attempt('user0', '10.0.0.1', 'fail'); attempt('user519', '10.0.0.1', 'fail');
  now += 10 * 60 * 1000 - 1; attempt('user519', '10.0.0.1', 'fail');
  now += 1; attempt('user300', '10.0.0.1', 'fail');
  now += 10 * 60 * 1000; attempt('user519', '10.0.0.1', 'success');
  ref.throttle = steps;

  // Timestamps.
  const instants = [0, 1, -1, 1_700_000_000_123, 253402300799999, 253402300800000, -62167219200000, -62167219200001, 8.64e15, -8.64e15, 951782400000, 4107542400000];
  ref.timestamps = instants.map((ms) => ({ ms, iso: new Date(ms).toISOString() }));
  ref.expiry = [1, 24, 720].map((h) => ({ now: 1_700_000_000_123, hours: h, iso: new Date(1_700_000_000_123 + h * 60 * 60 * 1000).toISOString() }));

  fs.writeFileSync(path.join(out, 'reference.json'), JSON.stringify(ref));
  console.log(`generated: node ${process.version}; usernames ${ref.usernames.length}; lowercase ${ref.lowercase.count}; whitespace ${ref.whitespace.length}; passwords ${ref.passwords.length}; base64 ${ref.base64.length}; hashes ${ref.hashes.length} (node true ${ref.hashes.filter((h) => h.node).length}, zero-key true ${ref.hashes.filter((h) => h.zeroKey && h.node).length}); params ${ref.params.length} (accepted ${ref.params.filter((p) => p.accepted).length}); isIP ${ref.isIP.length}; throttle ${ref.throttle.length}`);
}

function verify() {
  const native = JSON.parse(fs.readFileSync(path.join(out, 'native-hashes.json'), 'utf8'));
  let failures = 0;
  for (const { password, encoded } of native) {
    const p = text(password);
    if (!verifyPassword(p, encoded)) { failures++; console.log(`refused own password: ${encoded.split('$').slice(0, 4).join('$')}`); }
    if (verifyPassword(`${p}!`, encoded)) { failures++; console.log('accepted another password'); }
    if (!isValidPasswordHash(encoded) || !/^scrypt\$16384\$8\$1\$[A-Za-z0-9+/]{22}==\$[A-Za-z0-9+/]{86}==$/.test(encoded)) { failures++; console.log('not the writer form'); }
  }
  console.log(`verified ${native.length} native hashes with node ${process.version}: ${failures} failures`);
  process.exit(failures ? 1 : 0);
}

if (mode === 'generate') generate(); else verify();
