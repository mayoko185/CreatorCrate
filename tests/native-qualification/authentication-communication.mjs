// Connected verification of typed authentication communication between the
// Node.js supervisor and client (src/native/worker-supervisor.js,
// src/native/authentication-client.js) and the worker's protocol 3
// transport, against a real authentication owner over a provisioned fixture
// installation: the native test binary's ignored
// `protocol::authentication::tests::connected::worker`, which serves stdin
// and writes replies to fd 3 while its diagnostics go to stderr.
//
//   CREATORCRATE_AUTH_TEST_BINARY=<test binary> CREATORCRATE_OUTGOING=<root> \
//     node tests/native-qualification/authentication-communication.mjs plain
//   CREATORCRATE_AUTH_TEST_BINARY=<test binary> \
//     node tests/native-qualification/authentication-communication.mjs slow
//
// The supervisor, client, protocol and canonical payload encoding under test
// are the current tree's. The outgoing CSRF and keyed creation derivations
// they are compared with come only from CREATORCRATE_OUTGOING, the root of a
// verified `outgoing` historical reference (historical-reference.mjs), placed
// where packages resolve to this runtime's own dependencies.
//
// `plain` exercises the operations, exact UTF-16 input over many frames,
// the supported HTTP input contract beyond any aggregate bound (validated by
// the worker, never refused by the client), unpaired surrogates at page and
// field boundaries, concurrency and correlation, refusal of malformed and
// incomplete input, protected service beside stalled credential input,
// result ownership until a confirmed release (consumer failure, refused and
// uncertain releases injected), authorities bound to one action and target,
// the fixed-purpose derivations differentially against that historical
// reference, the allowance bounds and the clearing of
// page workspaces and sensitive frames. `slow` interrupts delivery: the
// owner is held briefly, a login is accepted and the session is closed with
// that login and a stalled assembly outstanding; the worker reports what it
// settled and the sessions it holds. Prints bounded JSON lines; exits 0 only
// when every check passed.
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
const load = (p) => import(pathToFileURL(path.join(root, p)).href);
const { NODE_COMMUNICATION, NativeWorkerError, startNativeWorker } = await load('src/native/worker-supervisor.js');
const { authenticationClient } = await load('src/native/authentication-client.js');
const { EXCHANGES, WorkerErrorResponse } = await load('src/native/worker-protocol.js');
const { encodeFingerprintFields } = await load('src/services/creation-operation-service.js');

const scenario = process.argv[2];
const binary = process.env.CREATORCRATE_AUTH_TEST_BINARY;
const outgoingRoot = process.env.CREATORCRATE_OUTGOING ? path.resolve(process.env.CREATORCRATE_OUTGOING) : null;
if (!['plain', 'slow'].includes(scenario) || !binary || (scenario === 'plain' && (!outgoingRoot || outgoingRoot === root))) {
  console.error('usage: CREATORCRATE_AUTH_TEST_BINARY=<binary> [CREATORCRATE_OUTGOING=<verified outgoing reference root>] authentication-communication.mjs plain|slow (plain needs the reference)');
  process.exit(2);
}

// The fixture installation's operator (authentication/service_tests.rs).
const USERNAME = 'operator.one';
const PASSWORD = 'correct horse battery staple';
// The fixture installation's pepper (authentication::service_tests::PEPPER).
const FIXTURE_PEPPER = '0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0';
const BODY_UNITS = 102_380;
const { authentication: allowance } = NODE_COMMUNICATION;
// The code units of one input page: 36,864 encoded bytes.
const PAGE_UNITS = ((allowance.pageCharacters / 4) * 3) / 2;

// Every buffer the client allocates (its page workspaces), kept to check that
// each is cleared once its page is encoded.
const workspaces = [];
const allocate = Buffer.alloc;
Buffer.alloc = function alloc(size, ...rest) {
  const buffer = allocate.call(this, size, ...rest);
  if (new Error().stack.includes('authentication-client.js')) workspaces.push(buffer);
  return buffer;
};

const results = [];
let failed = 0;
function check(name, ok, detail = undefined) {
  if (!ok) failed += 1;
  const line = JSON.stringify({ check: name, ok: Boolean(ok), ...(detail === undefined ? {} : { detail }) });
  results.push(line);
  console.log(line.length > 600 ? `${line.slice(0, 600)}...` : line);
}
function outcomeOf(value) {
  if (value instanceof Error) return `${value.name}:${value.code ?? value.message}`;
  return { outcome: value?.outcome, refusal: value?.refusal?.code };
}
async function refusal(promise) {
  try {
    await promise;
    return null;
  } catch (err) {
    return err instanceof WorkerErrorResponse ? err.code : `${err.name}:${err.code ?? err.message}`;
  }
}

// Every frame written to the worker, kept to check that the sensitive ones
// are cleared once the stream is done with them.
const written = [];
process.env.CREATORCRATE_AUTH_SCENARIO = scenario;
const worker = await startNativeWorker({
  executable: '/bin/sh',
  leadingArgs: [
    '-c',
    'exec 3>&1 1>&2; exec "$0" protocol::authentication::tests::connected::worker --exact --ignored --nocapture --test-threads 1',
    binary,
  ],
  qualifyJobs: { inputRoot: '/nonexistent/input', workspaceRoot: '/nonexistent/workspace' },
  authentication: true,
  startupTimeoutMs: 60_000,
  requestTimeoutMs: 60_000,
  hooks: {
    spawned(child) {
      const write = child.stdin.write.bind(child.stdin);
      child.stdin.write = (chunk, ...rest) => {
        if (Buffer.isBuffer(chunk) && chunk.toString('latin1').includes('"type":"auth_')) written.push(chunk);
        return write(chunk, ...rest);
      };
    },
  },
});
check('authentication granted on a correlated job session', worker.authentication && worker.correlated, worker.identity.capabilities);
const client = authenticationClient(worker);
check('one client per session', authenticationClient(worker) === client);

const units = (s) => Array.from({ length: s.length }, (_, i) => s.charCodeAt(i));
const base64 = (s) => {
  const b = Buffer.alloc(s.length * 2);
  for (let i = 0; i < s.length; i += 1) b.writeUInt16LE(s.charCodeAt(i), i * 2);
  return b.toString('base64');
};

if (scenario === 'plain') {
  const standing = await client.standing();
  check('standing', standing.outcome === 'standing' && standing.enabled === true && standing.operational === true, standing);

  const login = await client.login({ username: USERNAME, password: PASSWORD, address: '192.0.2.1' });
  check('ordinary login', login.outcome === 'session_issued' && typeof login.token === 'string', login.outcome === 'session_issued' ? login.outcome : login);
  if (login.outcome !== 'session_issued') {
    await worker.close();
    console.log(JSON.stringify({ stderr: worker.diagnostics().stderr.slice(-1500) }));
    process.exit(1);
  }

  // The largest input a request body carries: the current password and two
  // new ones of 51,176 code units, each with unpaired surrogates of both
  // kinds and non-BMP pairs, sent over several frames.
  const half = Math.floor((BODY_UNITS - PASSWORD.length) / 2);
  const pattern = 'a\uD800b\uDC00é😀z';
  const next = (pattern.repeat(Math.ceil(half / pattern.length))).slice(0, half - 1) + '\uD800';
  const lossy = next.toWellFormed();
  check('the new password has its full length and an unpaired surrogate', next.length === half && !next.isWellFormed());
  const mismatch = await client.withSession({ token: login.token }, async (session, initiator) => {
    check('session resolution carries a CSRF token, never the secret', session.outcome === 'session'
      && typeof session.csrf_token === 'string' && session.operator === USERNAME && !('csrf_secret' in session), Object.keys(session));
    return initiator.changePassword({ current: PASSWORD, new: next, confirmation: lossy });
  });
  check('a confirmation differing only in an unpaired surrogate is refused', mismatch.outcome === 'refused'
    && mismatch.refusal?.code === 'invalid_new_credentials' && mismatch.refusal?.password?.includes('mismatch'), mismatch);
  const before = worker.communication().framesWritten;
  const changed = await client.withSession({ token: login.token }, (session, initiator) => initiator.changePassword({
    current: PASSWORD, new: next, confirmation: next,
  }));
  const frames = worker.communication().framesWritten - before;
  check('the largest body input changes the password across frames', changed.outcome === 'password_changed' && frames > 8, { changed, frames });
  const late = await client.withSession({ token: login.token }, (session, initiator) => initiator);
  check('a session handle refuses once its resolution was released',
    (await refusal(late.disable({ username: USERNAME, current: next }))) === 'NativeWorkerError:authentication_state');

  const exact = await client.login({ username: USERNAME, password: next, address: '192.0.2.2' });
  check('the exact multi-frame password verifies', exact.outcome === 'session_issued', { outcome: exact.outcome });

  // NAA-WP5-C: protected work is accepted only under the request's own
  // current authority, resolved by the worker from the request's evidence
  // and consumed at the actual acceptance; settlement needs none.
  const own = await client.login({ username: USERNAME, password: next, address: '192.0.2.20' });
  const ownCsrf = (await client.lookup({ token: own.token })).csrf_token;
  const submit = (submission, authority) => worker.jobRequest('job_submit', {
    submission, job: { kind: 'legacy_convert', project: 'wp5c' }, ...(authority ?? {}),
  });
  check('protected work without its own authority is refused', (await refusal(submit(1))) === 'authority_required');
  const forgedClaims = await refusal(worker.jobRequest('job_submit', {
    submission: 1, job: { kind: 'legacy_convert', project: 'wp5c' }, operator: USERNAME, owner_key: 'f'.repeat(64), authorized: true,
  }));
  check('frontend identity and authorization claims establish nothing', forgedClaims === 'authority_required', forgedClaims);
  // NAA-WP5-C-C1: an authority is bound to its one action and target.
  const submitting = (submission) => ({ action: 'job_submit', target: { submission, kind: 'legacy_convert', project: 'wp5c' } });
  const nonAscii = await client.withAuthority({ session: own.token, csrf: 'é'.repeat(ownCsrf.length), ...submitting(1) }, (result) => result);
  check('a malformed non-ASCII CSRF token is refused, never thrown', nonAscii.outcome === 'denied' && nonAscii.code === 'csrf_invalid', nonAscii);
  const reading = await client.withAuthority({ session: own.token, action: 'job_query', target: { job: 0 } }, (result, authority) => submit(1, authority)
    .then(() => 'accepted', (err) => err.code));
  check('a reading authority accepts no new work', reading === 'authority_mismatch', reading);
  const elsewhere = await client.withAuthority({ session: own.token, csrf: ownCsrf, ...submitting(5) }, (result, authority) => submit(1, authority)
    .then(() => 'accepted', (err) => err.code));
  check('an authority for another submission accepts nothing here', elsewhere === 'authority_mismatch', elsewhere);
  const misplaced = await client.withAuthority({ session: own.token, csrf: ownCsrf, action: 'job_cancel', target: { job: 1 } }, (result, authority) => submit(1, authority)
    .then(() => 'accepted', (err) => err.code));
  check('an authority for another action accepts nothing here', misplaced === 'authority_mismatch', misplaced);
  let job = null;
  let jobOwner = null;
  const accepted = await client.withAuthority({ session: own.token, csrf: ownCsrf, ...submitting(1) }, async (result, authority) => {
    const reply = await submit(1, authority);
    job = reply.job_id;
    jobOwner = reply.owner;
    const again = await refusal(submit(2, authority));
    return { result, accepted: reply.job_id === job && reply.state === 'queued', again };
  });
  check('the request\'s own current authority is accepted once', accepted.result.outcome === 'authorized'
    && accepted.result.principal === 'operator' && accepted.accepted && Number.isSafeInteger(job)
    && accepted.again === 'authentication_state', accepted);
  const stale = await client.withAuthority({ session: own.token, csrf: ownCsrf, ...submitting(2) }, async (result, authority) => {
    await client.logout({ token: own.token });
    return refusal(submit(2, authority));
  });
  check('a logout before acceptance refuses the earlier authority', stale === 'authority_stale', stale);
  const gone = await client.withAuthority({ session: own.token, csrf: ownCsrf, ...submitting(3) }, (result) => result);
  check('a revoked session authorizes nothing', gone.outcome === 'denied' && gone.code === 'unauthenticated', gone);
  const settling = await worker.jobRequest('job_status', { job_id: job }, { owner: jobOwner });
  check('accepted work stays accepted and its owner settles without renewed authority',
    settling.job_id === job && settling.state !== 'cancelled', { state: settling.state });
  const control = await refusal(worker.jobRequest('job_cancel', { job_id: job }, { owner: jobOwner }));
  check('user-directed control needs current authority', control === 'authority_required', control);
  const exactCsrf = (await client.lookup({ token: exact.token })).csrf_token;
  const otherJob = await client.withAuthority({ session: exact.token, csrf: exactCsrf, action: 'job_cancel', target: { job: job + 1 } },
    (result, authority) => refusal(worker.jobRequest('job_cancel', { job_id: job, ...authority }, { owner: jobOwner })));
  check('an authority for another job controls nothing here', otherJob === 'authority_mismatch', otherJob);
  const controlled = await client.withAuthority({ session: exact.token, csrf: exactCsrf, action: 'job_cancel', target: { job } },
    (result, authority) => worker.jobRequest('job_cancel', { job_id: job, ...authority }, { owner: jobOwner }));
  check('current authority controls the accepted work', controlled.stop_requested === true || controlled.state === 'cancelled', outcomeOf(controlled));

  // NAA-WP5-C-C1 fixed-purpose derivations, differentially against the
  // outgoing Node modules under the fixture's pepper.
  const outgoingModule = (p) => import(pathToFileURL(path.join(outgoingRoot, p)).href);
  const { generateAnonCsrf, verifyAnonCsrf } = await outgoingModule('src/middleware/csrf.js');
  const { createCreationOperationService } = await outgoingModule('src/services/creation-operation-service.js');
  const minted = await client.preLoginCsrf({});
  check('a pre-login CSRF secret and token are minted together and verify as the outgoing middleware',
    minted.outcome === 'csrf' && typeof minted.secret === 'string' && verifyAnonCsrf(minted.token, minted.secret), outcomeOf(minted));
  const anon = generateAnonCsrf();
  const anonOk = await client.preLoginCsrf({ cookie: anon.secret, submitted: anon.token });
  const anonBad = await client.preLoginCsrf({ cookie: anon.secret, submitted: [...anon.token].reverse().join('') });
  check('the outgoing pre-login token verifies, and only it', anonOk.token === anon.token && anonOk.verified === true
    && anonOk.secret === undefined && anonBad.verified === false, { ok: outcomeOf(anonOk), bad: anonBad.verified });
  const visitorCsrf = await client.visitorCsrf({ visitor: 'v'.repeat(43) });
  check('visitor CSRF is refused while authentication is enabled', visitorCsrf.outcome === 'denied' && visitorCsrf.code === 'mode_mismatch', visitorCsrf);
  const GEN3 = '3'.repeat(32);
  const creations = createCreationOperationService({ installationSecret: FIXTURE_PEPPER, repository: { getCurrentGeneration: () => GEN3 } });
  const operatorKey = creations.deriveOwnerKey({ kind: 'operator', identity: USERNAME });
  const installationId = creations.verifyTicket(creations.reconstructTicket({ operationId: 'ab'.repeat(16), generation: GEN3, ownerKey: operatorKey,
    operationType: 'projects.asset-category.disabled.create', targetScope: 'project:7:asset-categories', admissionDeadline: 1 }),
  { ownerKey: operatorKey, operationType: 'projects.asset-category.disabled.create', targetScope: 'project:7:asset-categories', purpose: 'recover' }).claims.installationId;
  const owner = await client.creationOwner({ session: exact.token });
  check('the creation owner is the operator\'s outgoing owner key and installation', owner.outcome === 'creation_owner'
    && owner.owner_key === operatorKey && owner.installation_id === installationId, outcomeOf(owner));
  const visitorOwner = await client.creationOwner({ visitor: 'v'.repeat(43) });
  check('a visitor cookie establishes no creation owner while authentication is enabled', visitorOwner.outcome === 'denied'
    && visitorOwner.code === 'unauthenticated', visitorOwner);
  const forgedOwner = await client.creationOwner({ session: `${exact.token}x` });
  check('a forged session establishes no creation owner', forgedOwner.outcome === 'denied', forgedOwner);
  const row = { operationId: 'ab'.repeat(16), generation: GEN3, ownerKey: operatorKey, operationType: 'projects.asset-category.disabled.create',
    targetScope: 'project:7:asset-categories', admissionDeadline: Date.now() + 600_000 };
  const tickets = { original: creations.reconstructTicket(row), recovery: creations.recoveryTicket(row),
    foreign: creations.reconstructTicket({ ...row, ownerKey: creations.deriveOwnerKey({ kind: 'browser', identity: 'v'.repeat(43) }) }) };
  const verdicts = [];
  for (const [name, ticket] of Object.entries(tickets)) {
    for (const [purpose, generation] of [['admit', GEN3], ['admit', '4'.repeat(32)], ['recover', undefined]]) {
      for (const scope of [row.targetScope, 'project:8:asset-categories']) {
        const query = { operationType: row.operationType, targetScope: scope, purpose };
        // eslint-disable-next-line no-await-in-loop
        const native = await client.verifyCreationTicket({ session: exact.token, ticket, ...query, generation });
        const outgoing = createCreationOperationService({ installationSecret: FIXTURE_PEPPER, repository: { getCurrentGeneration: () => generation ?? GEN3 } })
          .verifyTicket(ticket, { ownerKey: operatorKey, ...query });
        const same = outgoing.ok
          ? native.outcome === 'ticket_verified' && native.capability === outgoing.claims.capability && native.owner_key === operatorKey
            && native.operation_id === row.operationId && native.installation_id === installationId && native.generation === row.generation && native.admission_deadline === row.admissionDeadline
          : native.outcome === 'denied' && native.code === outgoing.code;
        verdicts.push({ name, purpose, generation, scope, same, native: native.code ?? native.capability, outgoing: outgoing.code ?? outgoing.claims.capability });
      }
    }
  }
  check('ticket verification answers as the outgoing service for the requester\'s own owner key', verdicts.every((v) => v.same),
    verdicts.filter((v) => !v.same));
  const forgedTicket = await client.verifyCreationTicket({ session: exact.token, ticket: `${tickets.original}A`, operationType: row.operationType,
    targetScope: row.targetScope, purpose: 'recover' });
  check('a forged ticket is refused', forgedTicket.outcome === 'denied' && /^TICKET_/.test(forgedTicket.code), forgedTicket);
  const canonical = encodeFingerprintFields([['name', 'Drafts é "\\"'], ['count', 3], ['hidden', false], ['slug', null],
    ['tags', { set: ['b', 'a'] }], ['file', { sha256: 'c'.repeat(64) }]]);
  const expected = creations.computeFingerprint(row.operationType, canonical);
  const digest = await client.creationFingerprint({ operationType: row.operationType, canonical });
  const matches = await client.creationFingerprint({ operationType: row.operationType, canonical,
    stored: { version: expected.fingerprintVersion, digest: expected.payloadFingerprint } });
  const differs = await client.creationFingerprint({ operationType: row.operationType, canonical: encodeFingerprintFields([['name', 'Drafts e']]),
    stored: { version: expected.fingerprintVersion, digest: expected.payloadFingerprint } });
  check('the version-1 fingerprint is the outgoing service\'s, and matches only its own canonical bytes',
    digest.digest === expected.payloadFingerprint && digest.version === expected.fingerprintVersion
    && matches.matches === true && differs.matches === false,
    { digest: digest.outcome, matches: matches.matches, differs: differs.code ?? differs.matches });
  const undoOwner = await client.pageUndo({ session: exact.token, step: 'owner' });
  const receipt = { deletionId: 'cd'.repeat(32), ownerKey: undoOwner.owner_key, noteId: 7, expiresAt: Date.now() + 60_000 };
  const undoToken = await client.pageUndo({ session: exact.token, step: 'token', receipt });
  const undone = await client.pageUndo({ session: exact.token, step: 'verify', receipt, submitted: undoToken.token });
  const undoWrong = await client.pageUndo({ session: exact.token, step: 'verify', receipt, submitted: `${undoToken.token}x` });
  const undoForeign = await client.pageUndo({ session: exact.token, step: 'token', receipt: { ...receipt, ownerKey: 'e'.repeat(64) } });
  const undoMalformed = await client.pageUndo({ session: exact.token, step: 'token', receipt: { ...receipt, deletionId: 'cd'.repeat(16) } });
  check('Page Undo tokens are bound to the requester\'s own receipt', undoOwner.outcome === 'page_undo_owner'
    && undoToken.outcome === 'page_undo_token' && undone.outcome === 'page_undo_verified'
    && undoWrong.code === 'undo_unavailable' && undoForeign.code === 'undo_unavailable' && undoMalformed.code === 'receipt_invalid',
  { owner: undoOwner.outcome, token: undoToken.outcome, verify: undone.outcome, wrong: undoWrong.code, foreign: undoForeign.code, malformed: undoMalformed.code });
  const derivedText = JSON.stringify([minted, anonOk, owner, verdicts, digest, undoOwner, undoToken]);
  check('no derivation discloses the pepper', !derivedText.includes(FIXTURE_PEPPER), null);
  const old = await client.login({ username: USERNAME, password: PASSWORD, address: '192.0.2.3' });
  check('the old password is refused', old.outcome === 'refused' && old.refusal?.code === 'login_failed', old);
  const other = await client.login({ username: USERNAME, password: 12, address: '192.0.2.4' });
  check('a non-string password is refused', other.outcome === 'refused' && other.refusal?.code === 'login_failed', other);
  const beyond = await client.login({ username: USERNAME, password: 'x'.repeat(BODY_UNITS + 1), address: '192.0.2.5' }).catch((err) => err);
  check('an input beyond 102,380 code units reaches the worker', beyond.outcome === 'refused' && beyond.refusal?.code === 'login_failed', outcomeOf(beyond));

  // Independent concurrent requests, each answered as its own. The first
  // session was revoked by the password change.
  const tokens = [exact.token, 'not-a-session', login.token, `${exact.token}x`];
  const concurrent = await Promise.all([
    ...tokens.map((token) => client.lookup({ token })),
    client.standing(),
    client.login({ username: USERNAME, password: next, address: '198.51.100.1' }),
    client.login({ username: USERNAME, password: 'wrong', address: '198.51.100.2' }),
    client.login({ username: USERNAME, password: next, address: '198.51.100.3' }),
  ]);
  const outcomes = concurrent.map((r) => r.outcome);
  check('concurrent requests are correlated exactly', JSON.stringify(outcomes) === JSON.stringify([
    'session', 'no_session', 'no_session', 'no_session', 'standing', 'session_issued', 'refused', 'session_issued',
  ]) && concurrent[5].token !== concurrent[7].token, outcomes);

  // Malformed, inconsistent and incomplete input; none is executed.
  check('an unknown operation is refused',
    (await refusal(worker.jobRequest('auth_begin', { operation: 'grant' }))) === 'malformed_message');
  const begun = await worker.jobRequest('auth_begin', {
    operation: 'login', address: '203.0.113.9', inputs: { username: { units: USERNAME.length }, password: { units: 3 } },
  });
  check('a declared request assembles', begun.state === 'assembling');
  const page = { auth_id: begun.auth_id, field: 'username', offset: 0 };
  check('a page that is not whole groups is refused',
    (await refusal(worker.jobRequest('auth_input', { ...page, data: 'abc' }, { owner: begun.owner }))) === 'authentication_input');
  // Its owner token ended with it, so nothing answers to either any longer.
  const GONE = ['unknown_authentication', 'owner_unknown'];
  const discarded = await refusal(worker.jobRequest('auth_query', { auth_id: begun.auth_id }, { owner: begun.owner }));
  check('the refused assembly is discarded whole', GONE.includes(discarded), discarded);
  const partial = await worker.jobRequest('auth_begin', {
    operation: 'login', address: '203.0.113.10',
    inputs: { username: { units: USERNAME.length, data: base64(USERNAME) }, password: { units: PASSWORD.length } },
  });
  const duplicate = await refusal(worker.jobRequest('auth_input', {
    auth_id: partial.auth_id, field: 'username', offset: 0, data: base64(USERNAME),
  }, { owner: partial.owner }));
  check('a duplicate page is refused', duplicate === 'authentication_input', duplicate);
  const stillThere = await refusal(worker.jobRequest('auth_query', { auth_id: partial.auth_id }, { owner: partial.owner }));
  // A refused page discards its whole request, which therefore never runs.
  check('an incomplete request is never executed', GONE.includes(stillThere), stillThere);
  const incomplete = await worker.jobRequest('auth_begin', {
    operation: 'login', address: '203.0.113.11', inputs: { username: { units: USERNAME.length, data: base64(USERNAME) }, password: { units: PASSWORD.length } },
  });
  const assembling = await worker.jobRequest('auth_query', { auth_id: incomplete.auth_id }, { owner: incomplete.owner });
  check('an incomplete request stays assembling', assembling.state === 'assembling');
  const cancelled = await worker.jobRequest('auth_release', { auth_id: incomplete.auth_id, how: 'surrendered' }, { owner: incomplete.owner });
  check('releasing incomplete input cancels it', cancelled.how === 'cancelled');
  const bare = await refusal(worker.jobRequest('auth_query', { auth_id: incomplete.auth_id }, { owner: '1' }));
  check('a bare identity grants nothing', bare !== null, bare);

  // Stalled credential input fills the credential slots; resolution,
  // standing and logout keep being served.
  const stalled = [];
  const stalledRefusals = [];
  for (let i = 0; i < 10; i += 1) {
    const begin = () => worker.jobRequest('auth_begin', {
      operation: 'login', address: `203.0.113.${20 + i}`, inputs: { username: { units: 4 }, password: { units: 4 } },
    });
    // eslint-disable-next-line no-await-in-loop
    const first = await begin().catch((err) => err);
    if (first instanceof Error) {
      stalledRefusals.push({ i, code: first.code, standing: client.usage() });
      // eslint-disable-next-line no-await-in-loop
      await new Promise((resolve) => { setTimeout(resolve, 200); });
      // eslint-disable-next-line no-await-in-loop
      stalled.push(await begin());
    } else {
      stalled.push(first);
    }
  }
  check('every credential slot admits stalled input', stalledRefusals.length === 0, stalledRefusals);
  const eleventh = await refusal(worker.jobRequest('auth_begin', {
    operation: 'login', address: '203.0.113.40', inputs: { username: { units: 4 }, password: { units: 4 } },
  }));
  check('stalled credential input holds only the credential slots', eleventh === 'authentication_busy', eleventh);
  const served = await Promise.all([client.standing(), client.lookup({ token: exact.token }), client.lookup({ token: 'none' })]);
  check('protected service continues beside stalled input', served.map((r) => r.outcome).join() === 'standing,session,no_session');
  // The owner admits its 4 short units at once beside the stalled credential
  // input; the remaining slots keep room for protected settlement.
  const saturated = await Promise.all(Array.from({ length: 4 }, () => client.standing()));
  check('the remaining slots serve short requests at saturation', saturated.every((r) => r.outcome === 'standing'));
  for (const held of stalled) {
    // eslint-disable-next-line no-await-in-loop
    await worker.jobRequest('auth_release', { auth_id: held.auth_id, how: 'surrendered' }, { owner: held.owner });
  }

  // A delivered result stays owned until its release: transmission is not
  // consumption.
  let repeated = 0;
  const held = await client.lookup({ token: exact.token }, {
    consume: async (result, request) => {
      for (let i = 0; i < 3; i += 1) {
        // eslint-disable-next-line no-await-in-loop
        const again = await worker.jobRequest('auth_query', { auth_id: request.auth_id }, { owner: request.owner });
        if (again.state === 'completed' && again.result.outcome === result.outcome) repeated += 1;
      }
      return request;
    },
  });
  check('a result is retained until its release', repeated === 3);
  check('a released request is gone', GONE.includes(await refusal(worker.jobRequest('auth_query', { auth_id: held.auth_id },
    { owner: held.owner }))));

  const loggedOut = await client.logout({ token: exact.token });
  check('individual logout', loggedOut.outcome === 'logged_out' && loggedOut.revoked === true, loggedOut);
  check('the logged-out session no longer resolves', (await client.lookup({ token: exact.token })).outcome === 'no_session');
  check('global invalidation', (await client.invalidate()).outcome === 'invalidated');
  check('no session survives invalidation', (await client.lookup({ token: concurrent[5].token })).outcome === 'no_session');

  const settled = client.usage();
  check('the client returned every admission and workspace', settled.admitted === 0 && settled.credential === 0
    && settled.workspaceBytes === 0 && settled.pages === 0 && settled.retained === 0, settled);

  // WP5-B-R1-F01: the supported HTTP contract, never narrowed by the client;
  // the worker validates and classifies every input.
  const fresh = await client.login({ username: USERNAME, password: next, address: '192.0.2.60' });
  check('a fresh session for the compatibility checks', fresh.outcome === 'session_issued', outcomeOf(fresh));
  const asSession = (token, act) => client.withSession({ token }, (resolution, initiator) => act(initiator)).catch((err) => err);
  for (const [name, username, current] of [
    ['an URL-encoded currentPassword of 102,384 units', USERNAME, 'w'.repeat(102_384)],
    ['JSON inputs of 102,442 units with the operator username', USERNAME, 'w'.repeat(102_442 - USERNAME.length)],
    ['URL-encoded inputs of 102,448 units with the operator username', USERNAME, 'w'.repeat(102_448 - USERNAME.length)],
    ['an oversized invalid username within the body', 'u'.repeat(102_384), 'w'],
  ]) {
    // eslint-disable-next-line no-await-in-loop
    const disabled = await asSession(fresh.token, (initiator) => initiator.disable({ username, current }));
    check(`disablement with ${name} is validated by the worker`, disabled.outcome === 'refused', outcomeOf(disabled));
  }
  const enabled = await client.enable({ username: USERNAME, password: 'p'.repeat(102_385), confirmation: 'p' }).catch((err) => err);
  check('enablement with a 102,385-unit password is validated by the worker', enabled.outcome === 'refused', outcomeOf(enabled));
  const unchanged = await asSession(fresh.token, (initiator) => initiator.changePassword({
    current: 'c'.repeat(102_384), new: 'x', confirmation: 'x',
  }));
  check('a password change with a 102,384-unit current password is validated by the worker',
    unchanged.outcome === 'refused', outcomeOf(unchanged));
  check('no compatibility check disabled authentication', (await client.standing()).enabled === true);

  // Exact code units across page and field boundaries: unpaired surrogates
  // on both sides of page boundaries and a pair split by one, in a password
  // longer than the former aggregate bound, beside paged and inline fields.
  const edgeUnits = Array.from({ length: 6 * PAGE_UNITS + 7 }, (_, i) => 0x61 + (i % 26));
  Object.assign(edgeUnits, {
    [PAGE_UNITS - 1]: 0xD800, [PAGE_UNITS]: 0xD801,
    [2 * PAGE_UNITS - 1]: 0xDC00, [2 * PAGE_UNITS]: 0xDC01,
    [3 * PAGE_UNITS - 1]: 0xD83D, [3 * PAGE_UNITS]: 0xDE00,
    [edgeUnits.length - 1]: 0xDBFF,
  });
  let edge = '';
  for (let at = 0; at < edgeUnits.length; at += 4096) edge += String.fromCharCode(...edgeUnits.slice(at, at + 4096));
  const swapped = edge.slice(0, PAGE_UNITS - 1) + edge[PAGE_UNITS] + edge[PAGE_UNITS - 1] + edge.slice(PAGE_UNITS + 1);
  check('the boundary password is exact and not well formed', edge.length === edgeUnits.length && units(edge).every((u, i) => u === edgeUnits[i])
    && !edge.isWellFormed() && swapped.length === edge.length && swapped !== edge);
  // The confirmation is compared in UTF-16 code units, so it tells apart
  // what verification cannot: a password is hashed as UTF-8, where every
  // unpaired surrogate becomes U+FFFD (NAA-D04).
  for (const [name, confirmation] of [
    ['its well-formed form', edge.toWellFormed()],
    ['two unpaired surrogates swapped across a page boundary', swapped],
  ]) {
    // eslint-disable-next-line no-await-in-loop
    const mismatch = await asSession(fresh.token, (initiator) => initiator.changePassword({ current: next, new: edge, confirmation }));
    check(`a confirmation differing from the boundary password by ${name} is refused`, mismatch.outcome === 'refused'
      && mismatch.refusal?.code === 'invalid_new_credentials' && mismatch.refusal?.password?.includes('mismatch'), outcomeOf(mismatch));
  }
  const toEdge = await asSession(fresh.token, (initiator) => initiator.changePassword({ current: next, new: edge, confirmation: edge }));
  check('a password change of 272,374 code units across 17 pages', toEdge.outcome === 'password_changed', outcomeOf(toEdge));
  const edgeLogin = await client.login({ username: USERNAME, password: edge, address: '192.0.2.61' });
  check('the exact boundary password verifies', edgeLogin.outcome === 'session_issued', outcomeOf(edgeLogin));
  const short = await client.login({ username: USERNAME, password: edge.slice(0, -1), address: '192.0.2.64' });
  check('the boundary password one unit short is refused', short.outcome === 'refused' && short.refusal?.code === 'login_failed', outcomeOf(short));
  const paired = await client.login({ username: edge, password: edge, address: '192.0.2.65' });
  check('two paged fields stay apart', paired.outcome === 'refused' && paired.refusal?.code === 'login_failed', outcomeOf(paired));

  // N2: one release per request; ownership ends only when it is confirmed.
  const real = worker.jobRequest;
  const releases = [];
  let inject = null;
  worker.jobRequest = function jobRequest(type, fields, options) {
    if (type === 'auth_release') {
      releases.push(fields.how);
      const injected = inject;
      inject = null;
      if (injected) return injected(() => real.call(worker, type, fields, options));
    }
    return real.call(worker, type, fields, options);
  };
  const ask = (request) => real.call(worker, 'auth_query', { auth_id: request.auth_id }, { owner: request.owner });

  let surrendered = null;
  const failing = await client.lookup({ token: edgeLogin.token }, {
    consume: (result, request) => {
      surrendered = request;
      throw new Error('the consumer failed');
    },
  }).catch((err) => err);
  check('a failing consumer surrenders its result once', failing.message === 'the consumer failed'
    && releases.join() === 'surrendered' && client.usage().admitted === 0, { releases, usage: client.usage() });
  check('the surrendered result is gone', GONE.includes(await refusal(ask(surrendered))));

  const FINAL = `final ${edge.slice(0, 8)}`;
  let refused = null;
  releases.length = 0;
  const changedAgain = await asSession(edgeLogin.token, (initiator) => {
    inject = () => Promise.reject(new WorkerErrorResponse({ code: 'authentication_state', message: 'an injected refusal', id: 0 }));
    return initiator.changePassword({ current: edge, new: FINAL, confirmation: FINAL }, {
      consume: (result, request) => {
        refused = request;
        return result;
      },
    });
  });
  check('a consumed mutation stands though its release was refused', changedAgain.outcome === 'password_changed', outcomeOf(changedAgain));
  check('a refused release is never followed by a surrender', releases.join() === 'consumed,consumed', releases);
  let usage = client.usage();
  check('a refused release keeps its admission', usage.admitted === 1 && usage.credential === 1 && usage.retained === 1, usage);
  const stillHeld = await ask(refused).catch((err) => err);
  check('the worker still holds what was not released', stillHeld.state === 'completed'
    && stillHeld.result?.outcome === 'password_changed', outcomeOf(stillHeld.result ?? stillHeld));
  const finalLogin = await client.login({ username: USERNAME, password: FINAL, address: '192.0.2.66' });
  check('the changed password is in force', finalLogin.outcome === 'session_issued', outcomeOf(finalLogin));

  let lost = null;
  releases.length = 0;
  inject = async (send) => {
    await send();
    throw new NativeWorkerError('connection_lost', 'an injected loss of the release answer');
  };
  const looked = await client.lookup({ token: finalLogin.token }, {
    consume: (result, request) => {
      lost = request;
      return result;
    },
  });
  check('a consumed result stands though its release is uncertain', looked.outcome === 'session', outcomeOf(looked));
  check('an uncertain release is never followed by a surrender', releases.join() === 'consumed', releases);
  usage = client.usage();
  check('an uncertain release keeps its admission', usage.admitted === 2 && usage.credential === 1 && usage.retained === 2, usage);
  check('the uncertain release did reach the worker', GONE.includes(await refusal(ask(lost))));
  worker.jobRequest = real;

  usage = client.usage();
  check('peaks stay within the approved allowance', usage.peaks.admitted <= allowance.requests
    && usage.peaks.credential <= allowance.credentialRequests && usage.peaks.pages <= allowance.pages
    && usage.peaks.workspaceBytes > 0 && usage.peaks.workspaceBytes <= allowance.pages * PAGE_UNITS * 2
    && usage.peaks.workspaceBytes <= allowance.requests * allowance.representationBytes && usage.workspaceBytes === 0, usage.peaks);
  check('every page workspace was cleared once encoded', workspaces.length > 0
    && workspaces.every((buffer) => buffer.length <= PAGE_UNITS * 2 && buffer.every((byte) => byte === 0)),
  { workspaces: workspaces.length, largest: Math.max(...workspaces.map((buffer) => buffer.length)) });
  const communication = worker.communication();
  check('exchanges stayed within the transport', Object.entries(EXCHANGES).every(([cls, limit]) => communication.peaks[cls] <= limit)
    && communication.peaks.control > 0, communication.peaks);
  const largest = Math.max(...written.map((frame) => frame.length));
  check('every sensitive frame was cleared once written', written.length > 0
    && written.every((frame) => frame.every((byte) => byte === 0)) && largest <= allowance.pageFrameBytes, { frames: written.length, largest });
} else {
  // The owner is held at its start; a login is accepted, an assembly stalls,
  // and the session closes before either finishes.
  const stalledInput = await worker.jobRequest('auth_begin', {
    operation: 'login', address: '203.0.113.50', inputs: { username: { units: USERNAME.length }, password: { units: PASSWORD.length } },
  });
  check('an assembly is outstanding', stalledInput.state === 'assembling');
  const accepted = worker.jobRequest('auth_begin', {
    operation: 'login', address: '203.0.113.51',
    inputs: { username: { units: USERNAME.length, data: base64(USERNAME) }, password: { units: PASSWORD.length, data: base64(PASSWORD) } },
  });
  const acceptance = await accepted;
  check('a login is accepted before the disconnect', acceptance.state === 'pending');
  const started = performance.now();
  const exit = await worker.close();
  check('retirement with outstanding assembly and delivery is bounded', exit.code === 0 && performance.now() - started < 30_000, {
    exit, ms: Math.round(performance.now() - started),
  });
}

if (scenario === 'plain') {
  const exit = await worker.close();
  check('the session ended cleanly', exit.code === 0, exit);
  await worker.exited;
  await new Promise((resolve) => { setImmediate(resolve); });
  const disposed = client.usage();
  check('retained admissions end with the confirmed exit', disposed.admitted === 0 && disposed.credential === 0
    && disposed.retained === 0, disposed);
}
const report = /AUTH-WORKER (\{.*\})/.exec(worker.diagnostics().stderr);
const native = report ? JSON.parse(report[1]) : null;
check('the worker reported its settlement', native !== null && native.code === 0 && native.units_returned === true, native);
if (scenario === 'slow' && native) {
  check('the accepted login committed although its delivery was interrupted', native.sessions === 1, native.sessions);
  check('its undelivered answer was disposed of by the owner', /unreceived: 1\b/.test(native.stats), native.stats);
}
console.log(JSON.stringify({ scenario, checks: results.length, failed }));
process.exit(failed === 0 ? 0 : 1);
