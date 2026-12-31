/**
 * In-memory stand-ins for the native authentication owner and the host
 * connection, for ordinary application-graph tests. The production frontend
 * side (src/auth/native-authority.js, src/native/job-delivery.js,
 * src/services/native-creation-operations.js) runs unchanged over them; only
 * what Core answers is simulated.
 *
 * They are never evidence of Core's own behavior: credential verification,
 * throttling, session storage, derivations and ticket issuance are accepted
 * against the real worker (native/, tests/native-qualification/).
 */
import crypto from 'node:crypto';
import { createNativeAuthority } from '../../src/auth/native-authority.js';
import { createCreationOperationRepository } from './creation-ledger.js';
import { createCreationOperationOrchestrator } from '../../src/services/creation-operation-orchestrator.js';
import {
  createNativeRequestCreationService,
  creationOwnerSubject,
  CURRENT_FINGERPRINT_VERSION,
} from '../../src/services/creation-operation-service.js';
import {
  CATALOGUE_REQUESTS, CREATION_READS, HEALTH_READ, HELPER_CHANGE, NOTIFICATION_READ, NOTIFICATION_SUBMIT, OBSERVATIONS, OBSERVATION_APPEND,
  WorkerErrorResponse,
} from '../../src/native/worker-protocol.js';
import { databaseGeneration } from '../../src/db.js';
import { applicationLogsOf, asStored } from './application-logs.js';
import { createCatalogueChangeCore } from './catalogue-changes-core.js';
import { asCore, createCatalogueCore, isCatalogueRequest } from './catalogue-core.js';
import { createCreationLedgerDouble } from './native-creation-ledger-double.js';
import { createNativeCreationOperations } from '../../src/services/native-creation-operations.js';
import { createWidgetCore } from './creation-fixture-domain.js';
import { createHelperSessionDouble, isCapability } from './helper-session-double.js';

export const TEST_USERNAME = 'admin';
export const TEST_PASSWORD = 'CorrectHorseBatteryStaple';
export const ADMISSION_WINDOW_MS = 7 * 24 * 60 * 60 * 1000;

const SESSION_TTL_MS = 24 * 60 * 60 * 1000;
const USERNAME = /^[a-z0-9](?:[a-z0-9_.-]{1,62})[a-z0-9]$/;
// Protected actions a plain GET may take without a submitted token.
const READ_ACTIONS = new Set([
  'job_query', 'job_status', 'result_read', 'report_read', 'recovery_view', 'recovery_obligations',
  'recovery_result', 'backup_list', 'backup_inspect', 'creation_resume', ...CATALOGUE_REQUESTS, ...CREATION_READS,
]);

const present = (value) => typeof value === 'string' && value.length > 0;
const normalized = (username) => (typeof username === 'string' ? username.trim().toLowerCase() : '');

function credentialRefusal({ username, password, confirmation }, { named = true } = {}) {
  const problems = [];
  if (typeof password !== 'string' || password.length < 12) problems.push('too_short');
  if (typeof password === 'string' && password !== password.trim()) problems.push('edge_whitespace');
  if (password !== confirmation) problems.push('mismatch');
  const invalidName = named && !USERNAME.test(normalized(username));
  if (!invalidName && problems.length === 0) return null;
  return {
    outcome: 'refused',
    refusal: { code: 'invalid_new_credentials', ...(invalidName ? { username_invalid: true } : {}), password: problems },
  };
}

const installations = new Map();

/**
 * The stand-in owner of one installation. The same `key` (an application data
 * root, or any name) is the same installation for the life of the test
 * process, so a rebuilt or "restarted" graph keeps its sessions and secrets.
 */
export function installationAuthentication(key) {
  const name = String(key);
  if (!installations.has(name)) installations.set(name, createInstallation(name));
  return installations.get(name);
}

function createInstallation(name) {
  const root = crypto.createHash('sha256').update(`creatorcrate-test-installation\0${name}`).digest();
  const derive = (purpose, ...parts) => crypto.createHmac('sha256', root)
    .update(JSON.stringify([purpose, ...parts])).digest('hex');
  const installationId = derive('installation').slice(0, 32);
  const sessions = new Map();
  const scripted = new Map();
  const calls = [];
  let enabled = false;
  let operator = { username: TEST_USERNAME, password: TEST_PASSWORD };

  const visitorToken = (visitor) => derive('visitor-csrf', visitor);
  const preLoginToken = (secret) => derive('pre-login-csrf', secret);
  /** The owner key of `{ kind: 'operator' | 'browser', identity }`. */
  const creationOwnerKey = ({ kind, identity }) => derive('creation-owner', kind, identity);
  const undoOwnerKey = (kind, identity) => derive('undo-owner', kind, identity);
  const undoToken = (receipt) => derive('undo-token', receipt.deletionId, receipt.ownerKey, receipt.noteId, receipt.expiresAt);
  const fingerprint = (operationType, canonical) => derive('fingerprint', operationType, Buffer.from(canonical).toString('base64'));

  function sessionOf(token) {
    const session = present(token) ? sessions.get(token) : undefined;
    if (!session) return null;
    if (session.expiresAt <= Date.now()) {
      sessions.delete(token);
      return null;
    }
    return session;
  }

  // Who `evidence` proves the requester is, in the installation's mode.
  function requester(evidence) {
    if (enabled) {
      const session = sessionOf(evidence.session);
      return session && { kind: 'operator', identity: session.username, undo: ['session', session.undoIdentity] };
    }
    return present(evidence.visitor)
      ? { kind: 'browser', identity: evidence.visitor, undo: ['browser', evidence.visitor] }
      : null;
  }

  function csrfVerified(evidence) {
    if (enabled) return evidence.csrf === sessionOf(evidence.session)?.csrfToken;
    return present(evidence.visitor) && evidence.csrf === visitorToken(evidence.visitor);
  }

  function signTicket(claims, ownerKey, capability) {
    const payload = Buffer.from(JSON.stringify([
      1, installationId, claims.generation, claims.operationId, claims.operationType, claims.targetScope, claims.admissionDeadline,
    ])).toString('base64url');
    return `${capability === 'verify' ? 'ccr1' : 'cco1'}.${payload}.${derive('ticket', capability, payload, ownerKey)}`;
  }

  /** The recover-purpose verification of `ticket` for `ownerKey`. */
  function verifyTicket(ticket, ownerKey) {
    const refused = (code) => ({ ok: false, code });
    const parts = typeof ticket === 'string' ? ticket.split('.') : [];
    if (parts.length !== 3) return refused('TICKET_MALFORMED');
    const capability = { cco1: 'deliver', ccr1: 'verify' }[parts[0]];
    if (capability === undefined) return refused(/^cc[or]\d+$/.test(parts[0]) ? 'TICKET_UNSUPPORTED_VERSION' : 'TICKET_MALFORMED');
    let claims;
    try {
      claims = JSON.parse(Buffer.from(parts[1], 'base64url').toString('utf8'));
    } catch {
      return refused('TICKET_MALFORMED');
    }
    if (!Array.isArray(claims) || claims.length !== 7) return refused('TICKET_MALFORMED');
    const [version, installation, generation, operationId, operationType, targetScope, admissionDeadline] = claims;
    if (installation !== installationId) return refused('TICKET_FOREIGN_INSTALLATION');
    const expected = signTicket({ generation, operationId, operationType, targetScope, admissionDeadline }, ownerKey, capability);
    if (expected !== ticket) return refused('TICKET_INVALID');
    return {
      ok: true,
      claims: Object.freeze({
        version, installationId, generation, operationId, operationType, targetScope, admissionDeadline, ownerKey, capability,
      }),
    };
  }

  function issueSession(username) {
    const token = crypto.randomBytes(32).toString('base64url');
    const session = {
      username, csrfToken: crypto.randomBytes(32).toString('hex'), undoIdentity: crypto.randomUUID(), expiresAt: Date.now() + SESSION_TTL_MS,
    };
    sessions.set(token, session);
    return { token, session };
  }

  const passwordChecks = (current) => (current === operator.password
    ? null : { outcome: 'refused', refusal: { code: 'current_password_incorrect' } });

  const answers = {
    standing: () => ({ outcome: 'standing', enabled, operational: true }),
    login({ username, password }) {
      if (!enabled || normalized(username) !== operator.username || password !== operator.password) {
        return { outcome: 'refused', refusal: { code: 'login_failed' } };
      }
      const { token, session } = issueSession(operator.username);
      return { outcome: 'session_issued', token, expires_at: session.expiresAt };
    },
    lookup({ token }) {
      const session = enabled ? sessionOf(token) : null;
      return session
        ? { outcome: 'session', operator: session.username, csrf_token: session.csrfToken, expires_at: session.expiresAt }
        : { outcome: 'no_session' };
    },
    logout: ({ token }) => ({ outcome: 'logged_out', revoked: sessions.delete(token) }),
    changePassword({ current, new: next, confirmation }) {
      const refused = passwordChecks(current) ?? credentialRefusal({ password: next, confirmation }, { named: false });
      if (refused) return refused;
      operator = { ...operator, password: next };
      sessions.clear();
      return { outcome: 'password_changed' };
    },
    disable({ current }) {
      const refused = passwordChecks(current);
      if (refused) return refused;
      enabled = false;
      sessions.clear();
      return { outcome: 'disabled' };
    },
    enable({ username, password, confirmation }) {
      if (enabled) return { outcome: 'refused', refusal: { code: 'already_enabled' } };
      const refused = credentialRefusal({ username, password, confirmation });
      if (refused) return refused;
      operator = { username: normalized(username), password };
      enabled = true;
      sessions.clear();
      return { outcome: 'enabled' };
    },
    invalidate() {
      sessions.clear();
      return { outcome: 'invalidated' };
    },
    preLoginCsrf({ cookie, submitted }) {
      const secret = cookie ?? crypto.randomBytes(32).toString('base64url');
      return {
        outcome: 'csrf', token: preLoginToken(secret), ...(cookie === undefined ? { secret } : {}),
        ...(submitted === undefined ? {} : { verified: submitted === preLoginToken(secret) }),
      };
    },
    visitorCsrf({ visitor, submitted }) {
      if (enabled) return { outcome: 'denied', code: 'mode_mismatch' };
      const secret = visitor ?? crypto.randomBytes(32).toString('base64url');
      return {
        outcome: 'csrf', token: visitorToken(secret), ...(visitor === undefined ? { secret } : {}),
        ...(submitted === undefined ? {} : { verified: submitted === visitorToken(secret) }),
      };
    },
    pageUndo({ step, receipt, submitted, ...evidence }) {
      const who = requester(evidence);
      if (!who) return { outcome: 'denied', code: 'unauthenticated' };
      const ownerKey = undoOwnerKey(...who.undo);
      if (step === 'owner') return { outcome: 'page_undo_owner', owner_key: ownerKey };
      if (receipt.ownerKey !== ownerKey) return { outcome: 'denied', code: 'authority_mismatch' };
      if (step === 'token') return { outcome: 'page_undo_token', token: undoToken(receipt) };
      return submitted === undoToken(receipt) ? { outcome: 'page_undo_verified' } : { outcome: 'denied', code: 'undo_token_invalid' };
    },
    creationOwner(evidence) {
      const who = requester(evidence);
      if (!who) return { outcome: 'denied', code: 'creation_owner_unresolved' };
      return { outcome: 'creation_owner', owner_key: creationOwnerKey(who), installation_id: installationId };
    },
    verifyCreationTicket({ ticket, operationType, targetScope, ...evidence }) {
      const who = requester(evidence);
      if (!who) return { outcome: 'denied', code: 'creation_owner_unresolved' };
      const verified = verifyTicket(ticket, creationOwnerKey(who));
      if (!verified.ok) return { outcome: 'denied', code: verified.code };
      const { claims } = verified;
      if (claims.operationType !== operationType) return { outcome: 'denied', code: 'TICKET_TYPE_MISMATCH' };
      if (claims.targetScope !== targetScope) return { outcome: 'denied', code: 'TICKET_SCOPE_MISMATCH' };
      return {
        outcome: 'ticket_verified', installation_id: claims.installationId, generation: claims.generation,
        operation_id: claims.operationId, operation_type: claims.operationType, target_scope: claims.targetScope,
        admission_deadline: claims.admissionDeadline, owner_key: claims.ownerKey, capability: claims.capability,
      };
    },
    creationFingerprint({ operationType, canonical, stored }) {
      const digest = fingerprint(operationType, canonical);
      return stored === undefined
        ? { outcome: 'fingerprint', version: CURRENT_FINGERPRINT_VERSION, digest }
        : { outcome: 'fingerprint_match', matches: stored.digest === digest };
    },
    authorize({ action, creation, ...evidence }) {
      // A capability is the only evidence of a helper's requests, and of no other.
      if (HELPER_ACTIONS.has(action)) {
        return isCapability(evidence.session) ? { outcome: 'authorized' } : { outcome: 'denied', code: 'capability_invalid' };
      }
      const who = requester(evidence);
      if (!who) return { outcome: 'denied', code: 'unauthenticated' };
      if (!READ_ACTIONS.has(action) && !csrfVerified(evidence)) return { outcome: 'denied', code: 'csrf_invalid' };
      if (creation !== undefined) {
        const verified = verifyTicket(creation.ticket, creationOwnerKey(who));
        if (!verified.ok) return { outcome: 'denied', code: verified.code };
      }
      return { outcome: 'authorized' };
    },
  };

  async function answer(method, request) {
    calls.push(method);
    const planned = scripted.get(method)?.shift();
    if (planned === undefined) return answers[method](request ?? {});
    const outcome = typeof planned === 'function' ? await planned(request, answers[method]) : planned;
    if (outcome instanceof Error) throw outcome;
    return outcome;
  }

  // Whom each authority resolved for a protected job request, as Core binds it.
  const authorities = new Map();
  const capabilities = new Map();
  const client = {
    usage: () => ({ retained: 0, retainedCredential: 0 }),
    async withSession({ token }, use) {
      const resolved = await answer('lookup', { token });
      return use(resolved, resolved.outcome === 'session' ? {
        changePassword: (inputs) => answer('changePassword', inputs),
        disable: (inputs) => answer('disable', inputs),
      } : null);
    },
    async withAuthority({ target: _target, creation: _creation, ...request }, use) {
      const outcome = await answer('authorize', request);
      if (outcome.outcome !== 'authorized') return use(outcome, null);
      const authority = crypto.randomUUID();
      if (HELPER_ACTIONS.has(request.action)) capabilities.set(authority, request.session);
      else authorities.set(authority, creationOwnerKey(requester(request)));
      try {
        return await use(outcome, { authority, authority_owner: 'test' });
      } finally {
        authorities.delete(authority);
        capabilities.delete(authority);
      }
    },
  };
  for (const method of Object.keys(answers)) client[method] ??= (request) => answer(method, request);

  const installation = {
    name,
    installationId,
    client,
    /** Every request the owner was sent, by method name, in order. */
    calls,
    get enabled() { return enabled; },
    get sessionCount() { return sessions.size; },
    visitorToken,
    /** The Undo token of a receipt, `{ deletionId, ownerKey, noteId, expiresAt }`. */
    undoToken,
    creationOwnerKey,
    signTicket,
    verifyTicket,
    fingerprint,
    ownerOfAuthority: (authority) => authorities.get(authority) ?? null,
    /** The capability an authority was resolved from, or null for an operator's. */
    capabilityOfAuthority: (authority) => capabilities.get(authority) ?? null,
    authorizes: (authority) => authorities.has(authority),
    /** Answers the next `method` request with `outcome` (a value, an Error or a function). */
    answerNext(method, outcome) {
      if (!answers[method]) throw new TypeError(`unknown owner request "${method}"`);
      scripted.set(method, [...(scripted.get(method) ?? []), outcome]);
    },
    /** Sets the installation's standing (and operator) as an earlier transition would have. */
    establish({ enabled: mode, username = TEST_USERNAME, password = TEST_PASSWORD }) {
      if (mode && !enabled) operator = { username, password };
      enabled = mode;
      return installation;
    },
    issueSession,
    /** The `createApp` options of a graph of this installation. */
    composition({
      database, projectsRoot, now, connection, notifications, observations,
    } = {}) {
      const nativeConnection = connection ?? issuingConnection(installation, {
        database, projectsRoot, now, notifications, observations,
      });
      return {
        nativeAuthority: createNativeAuthority({ connection: nativeConnection, client }),
        nativeConnection,
        nativeAuthEnabled: enabled,
      };
    },
  };
  return installation;
}

const SCOPED_CREATIONS = new Set([
  'notes.chapter.create', 'notes.page.create', 'notes.project-note.create', 'releases.selected-assets-release.create',
  'releases.category-release.create', 'releases.social-prep.activate', 'releases.social-prep.reissue',
  'projects.asset-category.disabled.create',
]);
const HELPER_ACTIONS = new Set([HELPER_CHANGE, 'helper_read']);
const refusal = (code) => new WorkerErrorResponse({ code, message: `the test connection does not serve this (${code})`, id: null });

/**
 * A host connection that serves creation-ticket issuance and an owner's view
 * of its creations against `database()`, has its catalogue reads and changes
 * answered by real Core workers (catalogue-core.js,
 * catalogue-changes-core.js) and refuses every other native request, so a graph over
 * it reads Backups and native processing as unavailable. The application's own
 * notification work is served only with `notifications`: every graph's
 * context begins with some, for which each test would start two workers.
 * What the application logs is stored as it is sent, and whether the database
 * answers is asked of it directly; with `observations` Core serves both.
 */
export function issuingConnection(installation, {
  database = () => null, projectsRoot = null, now = () => Date.now(), notifications = false, observations = false,
} = {}) {
  const jobs = new Map();
  let nextJob = 0;
  const catalogue = createCatalogueCore(database, { projectsRoot });
  const changes = createCatalogueChangeCore(database, { projectsRoot });
  const ownedCreations = createCreationLedgerDouble({ database, now });
  const helperSessions = createHelperSessionDouble(database);
  const reads = new Map();

  function decide(type, fields, ownerKey) {
    const db = database();
    const ledger = createCreationOperationRepository(db);
    const claimsOf = (row) => ({
      generation: row.generation, operationId: row.operationId, operationType: row.operationType,
      targetScope: row.targetScope, admissionDeadline: row.admissionDeadline,
    });
    const issued = (row, capability) => ({
      disposition: 'issued', operation_id: row.operationId, ticket: installation.signTicket(claimsOf(row), ownerKey, capability),
      issued_at: row.issuedAt, admission_deadline: row.admissionDeadline, capability,
    });
    if (type === 'creation_recover' || type === 'creation_resume') {
      const row = ledger.findOwnedOperationById({ operationId: fields.operation_id, ownerKey });
      return row ? issued(row, 'verify') : { disposition: 'not-found' };
    }
    // Core alone looks for what the scope names; a shelf is the fixture domain's.
    if (fields.scope.startsWith('fixture-shelf:')) {
      const shelf = db.prepare('SELECT archived FROM fixture_shelves WHERE id = ?').get(Number(fields.scope.slice('fixture-shelf:'.length)));
      if (shelf?.archived !== 0) return { disposition: 'scope-not-found' };
    }
    if (SCOPED_CREATIONS.has(fields.operation_type)) {
      const [, parent, id, category] = /^(book|chapter|project|release)s?[:/](\d+)(?::category:(\d+))?/.exec(fields.scope);
      const named = category === undefined ? db.prepare(`SELECT 1 FROM ${parent}s WHERE id = ?`).get(Number(id))
        : db.prepare('SELECT 1 FROM project_asset_categories WHERE project_id = ? AND id = ?').get(Number(id), Number(category));
      if (!named) return { disposition: 'scope-not-found' };
    }
    return db.transaction(() => {
      const at = now();
      const scope = { ownerKey, operationType: fields.operation_type, targetScope: fields.scope };
      if (fields.issuance === 'exclusive') {
        const counts = ledger.countOwnerScopeAttention({ ...scope, now: at });
        if (counts.accepted > 0 || counts.unused > 0) return { disposition: 'unresolved', counts: { ...counts } };
      }
      const row = {
        ...scope, operationId: crypto.randomBytes(16).toString('hex'), generation: ledger.getCurrentGeneration(),
        issuedAt: at, admissionDeadline: at + ADMISSION_WINDOW_MS,
      };
      ledger.insertIssued(row);
      return issued(row, 'deliver');
    }).immediate();
  }

  // One observation, stored as Core would store what it is sent.
  function observe(type, fields) {
    const db = database();
    if (!db?.open) throw refusal('database_unavailable');
    const summary = { operation: type.replace('observation_', ''), outcome: 'committed', refusal: null, removed: null, failure: null };
    if (fields.generation !== databaseGeneration(db)) return { ...summary, outcome: 'refused', refusal: 'stale_generation' };
    if (type !== OBSERVATION_APPEND) return { ...summary, removed: 0 };
    const {
      occurred_at_ms: occurredAtMs, project_id: projectId, correlation_id: correlationId, level, kind, subsystem, event, message, context, error,
    } = fields;
    applicationLogsOf(db).insert(asStored({
      occurredAtMs, projectId, correlationId, level, kind, subsystem, event, message, context, error,
    }));
    return summary;
  }

  function respond(type, fields) {
    if (OBSERVATIONS.has(type)) {
      const observation = asCore(() => observe(type, fields));
      nextJob += 1;
      jobs.set(nextJob, { observation });
      return { job_id: nextJob, state: 'queued', owner: String(900 + nextJob) };
    }
    if (type === HEALTH_READ) {
      if (Object.keys(fields).length > 0) throw refusal('malformed_message');
      try {
        database().prepare('SELECT 1').get();
      } catch {
        throw refusal('health_unavailable');
      }
      nextJob += 1;
      reads.set(-nextJob, { type: 'health' });
      return { read_id: -nextJob, state: 'pending', owner: String(900 + nextJob) };
    }
    if (HELPER_ACTIONS.has(type)) {
      const capability = installation.capabilityOfAuthority(fields.authority);
      if (capability === null) throw refusal('authority_required');
      nextJob += 1;
      if (type === HELPER_CHANGE) {
        jobs.set(nextJob, { helper_change: helperSessions.change(fields, capability) });
        return { job_id: nextJob, state: 'queued', owner: String(900 + nextJob) };
      }
      const records = helperSessions.read(fields, capability);
      reads.set(-nextJob, {
        type: 'asset_presence', delivery: 'paged', format: 1, bytes: 1, records,
      });
      return { read_id: -nextJob, state: 'pending', owner: String(900 + nextJob) };
    }
    if (type === 'read_page' && reads.has(fields.read_id)) return { read_id: fields.read_id, next: 1, records: reads.get(fields.read_id).records };
    if (CREATION_READS.has(type) || type === 'creation_close') {
      const ownerKey = installation.ownerOfAuthority(fields.authority);
      if (ownerKey === null) throw refusal('authority_required');
      nextJob += 1;
      if (type === 'creation_close') {
        jobs.set(nextJob, { creation_close: ownedCreations.close(fields, ownerKey) });
        return { job_id: nextJob, state: 'queued', owner: String(900 + nextJob) };
      }
      reads.set(-nextJob, ownedCreations.read(type, fields, ownerKey));
      return { read_id: -nextJob, state: 'pending', owner: String(900 + nextJob) };
    }
    if (type === 'read_query' && reads.has(fields.read_id)) {
      return { read_id: fields.read_id, state: 'completed', result: reads.get(fields.read_id) };
    }
    if (type === 'read_release' && reads.delete(fields.read_id)) return { read_id: fields.read_id, state: 'released' };
    if (type === 'creation_issue' || type === 'creation_prepare' || type === 'creation_recover' || type === 'creation_resume') {
      const ownerKey = installation.ownerOfAuthority(fields.authority);
      if (ownerKey === null) throw refusal('authority_required');
      nextJob += 1;
      let summary;
      try {
        summary = decide(type, fields, ownerKey);
      } catch (error) {
        if (/SQLITE_BUSY/.test(error?.code ?? '')) throw refusal('busy');
        throw error;
      }
      jobs.set(nextJob, { creation_ticket: summary });
      return { job_id: nextJob, state: 'queued', owner: String(900 + nextJob) };
    }
    if (type === 'job_query' && jobs.has(fields.job_id)) {
      return { job_id: fields.job_id, state: 'succeeded', result: jobs.get(fields.job_id) };
    }
    if (type === 'job_release' && jobs.delete(fields.job_id)) return { job_id: fields.job_id, state: 'succeeded' };
    throw refusal('unavailable');
  }

  let ended;
  const exited = new Promise((resolve) => { ended = resolve; });
  const connection = {
    state: 'ready',
    jobs: true,
    recovery: true,
    correlated: true,
    // Core's workers over the copies hold every job at its gate, as the host's does.
    gated: true,
    session: '1',
    exited,
    fence() {},
    async close() {
      connection.state = 'closed';
      ended({ code: 0 });
      return exited;
    },
    async jobRequest(type, fields, options = {}) {
      const refused = options.beforeWrite?.();
      if (refused) throw Object.assign(refused, { sent: false });
      options.onWrite?.();
      await null;
      if (!notifications && (type === NOTIFICATION_READ || type === NOTIFICATION_SUBMIT)) throw refusal('unavailable');
      if (observations && OBSERVATIONS.has(type)) return changes.jobRequest(type, fields, options);
      if (observations && type === HEALTH_READ) return catalogue.jobRequest(type, fields, options);
      if (changes.owns(type, fields)) {
        const accepting = type === 'job_submit' || (type === 'job_proceed' && fields.proceed === true);
        if (accepting && !installation.authorizes(fields.authority)) throw refusal('authority_required');
        return changes.jobRequest(type, fields, options);
      }
      if (isCatalogueRequest(type) && !HELPER_ACTIONS.has(type) && !reads.has(fields.read_id)) {
        if (CATALOGUE_REQUESTS.has(type) && !installation.authorizes(fields.authority)) throw refusal('authority_required');
        return catalogue.jobRequest(type, fields, options);
      }
      const reply = respond(type, fields);
      return options.consume ? options.consume(reply) : reply;
    },
  };
  return connection;
}

/**
 * The creation service of any number of owners, for tests that drive the
 * orchestrator directly. Its checks are production's
 * (`createNativeRequestCreationService`); owner keys, ticket verifications and
 * fingerprints come from the stand-in owner of `installation` (one, or its
 * key). `issue`, `reconstructTicket` and `recoveryTicket` stand in for Core's
 * ticket jobs.
 */
export function createCreationServiceDouble({
  installation, repository = null, now = () => Date.now(), admissionWindowMs = ADMISSION_WINDOW_MS,
}) {
  const owner = typeof installation === 'object' ? installation : installationAuthentication(installation);
  const boundTo = (ownerKey) => createNativeRequestCreationService({
    ownerKey,
    verifications: { get: (ticket) => owner.verifyTicket(ticket, ownerKey) },
    fingerprints: {
      get(key) {
        const split = key.indexOf('\n');
        return {
          fingerprintVersion: CURRENT_FINGERPRINT_VERSION,
          payloadFingerprint: owner.fingerprint(key.slice(0, split), Buffer.from(key.slice(split + 1), 'base64')),
        };
      },
    },
  });
  const unowned = boundTo(null);
  return {
    installationId: owner.installationId,
    now,
    deriveOwnerKey: (subject) => boundTo(owner.creationOwnerKey(subject)).deriveOwnerKey(subject),
    verifyTicket: (ticket, request) => boundTo(request?.ownerKey ?? null).verifyTicket(ticket, request),
    computeFingerprint: (operationType, bytes) => unowned.computeFingerprint(operationType, bytes),
    issue({ ownerKey, operationType, targetScope }) {
      const issuedAt = now();
      const row = {
        operationId: crypto.randomBytes(16).toString('hex'), generation: repository.getCurrentGeneration(),
        ownerKey, operationType, targetScope, issuedAt, admissionDeadline: issuedAt + admissionWindowMs,
      };
      const inserted = repository.insertIssued(row);
      if (inserted.status !== 'issued') throw new Error(`the test operation was not issued (${inserted.status})`);
      return {
        ticket: owner.signTicket(row, ownerKey, 'deliver'), operationId: row.operationId,
        generation: row.generation, admissionDeadline: row.admissionDeadline, issuedAt,
      };
    },
    reconstructTicket: (row) => owner.signTicket(row, row.ownerKey, 'deliver'),
    recoveryTicket: (row) => owner.signTicket(row, row.ownerKey, 'verify'),
  };
}

/**
 * The production orchestrator over a service double, with `issuingOver`'s
 * additions, for tests without HTTP or a connection.
 */
export function createIssuingOrchestrator({ database, repository, service, adapters }) {
  return issuingOver(createCreationOperationOrchestrator({ service, adapters }), { database, repository, service });
}

/**
 * An application graph's own orchestrator, driven without HTTP: any owner of
 * the graph's `installation` may act, over the graph's database and adapters.
 */
export function graphCreation(app, { database, installation, now = () => Date.now() }) {
  const repository = createCreationOperationRepository(database);
  const service = createCreationServiceDouble({ installation, repository, now });
  return {
    service,
    orchestrator: issuingOver(app.locals.creationOperationOrchestrator.forRequest(service), { database, repository, service }),
  };
}

// `orchestrator` with what Core does for it: `issue` as an issuance answers,
// `status`, `list`, `close` and `recover` as production asks for them
// (services/native-creation-operations.js), and for the fixture types `admit`
// and `deliver`.
function issuingOver(orchestrator, { database, repository, service }) {
  const ledger = createCreationLedgerDouble({ database: () => database, now: () => service.now() });
  const core = createWidgetCore({ database: () => database, now: () => service.now() });
  const asOwner = (ownerKey) => createNativeCreationOperations({
    orchestrator,
    now: () => service.now(),
    channel: () => ({
      read: async (type, fields) => ledger.read(type, fields, ownerKey),
      async issue(type, { operationType, scope, operationId }) {
        if (type === 'creation_close') return ledger.close({ operation_type: operationType, scope, operation_id: operationId }, ownerKey);
        const row = repository.findOwnedOperationById({ operationId, ownerKey });
        return { disposition: 'issued', ticket: service.recoveryTicket(row), capability: 'verify' };
      },
    }),
  });
  async function delivered(request, deliver) {
    const verified = orchestrator.verifyNativeDelivery(request);
    return verified.disposition === 'verified' ? orchestrator.completeNatively(verified.delivery, deliver) : verified;
  }
  return {
    ...orchestrator,
    status: (request) => asOwner(request.ownerKey).status(orchestrator, request),
    list: (request) => asOwner(request.ownerKey).list(orchestrator, request),
    close: (request) => asOwner(request.ownerKey).close(orchestrator, request),
    recover: ({ ownerKey, ...request }) => asOwner(ownerKey).recover(orchestrator, ownerKey, request),
    deliver: (request) => delivered(request, core.deliver),
    /** The admission alone, as of a delivery whose completion did not follow. */
    async admit(request) {
      let admitted = false;
      const told = await delivered(request, async (delivery) => {
        const settled = core.admit(delivery);
        admitted = settled === null;
        return settled ?? { disposition: 'not-run' };
      });
      return admitted ? { disposition: 'admitted' } : told;
    },
    /** The owner key of a request identity, or null when it has no owner. */
    resolveOwnerKey(identity) {
      const subject = creationOwnerSubject(identity);
      return subject && service.deriveOwnerKey(subject);
    },
    issue(request) {
      const checked = orchestrator.issuancePreflight(request);
      if (!checked.ok) return checked;
      const { operationType } = request;
      const target = { ownerKey: request.ownerKey, operationType, targetScope: checked.scope };
      if (checked.exclusive) {
        const counts = repository.countOwnerScopeAttention({ ...target, now: service.now() });
        if (counts.accepted > 0 || counts.unused > 0) {
          return { disposition: 'unresolved', operationType, scope: checked.scope, counts };
        }
      }
      return orchestrator.issuedDisposition({
        adapter: checked.adapter, operationType, scope: checked.scope, issued: service.issue(target),
      });
    },
  };
}
