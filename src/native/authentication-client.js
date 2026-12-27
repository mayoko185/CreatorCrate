// Typed authentication requests to the native worker's authentication owner,
// over a correlated job session granted the `authentication` capability
// (src/native/worker-supervisor.js; protocol/authentication.rs in the
// worker). The worker decides every authentication outcome; this module only
// declares a request's inputs, carries them in pages, follows the request to
// its result and ends its ownership. Nothing in production uses it yet.
//
// Inputs. Each string input is declared with its exact length in UTF-16 code
// units and carried as the standard Base64 of its UTF-16LE code units, so
// every JavaScript string, unpaired surrogates included, reaches the worker
// exactly; a non-string input is declared `absent` (undefined) or `other`.
// Inputs that fit one page travel with the declaration, as far as the
// declaration's frame holds them beside its other members; the rest follow
// in pages of 49,152 Base64 characters (36,864 encoded bytes). No input is
// limited here, alone or together: the supported HTTP contract carries
// inputs from outside the request body too, and only the worker's owner
// classifies a request it can never hold. Each page is encoded on its own
// into a workspace of at most 36,864 bytes, taken only while one of the
// session's page permits is held, so a request never holds a representation
// of its whole input.
//
// Ownership. A session holds at most 16 admitted requests, at most 10 of them
// credential requests (login, password change, enablement, disablement),
// so session resolution, logout, invalidation and standing keep their own
// room; a request beyond those bounds is refused `busy` before anything of
// it is sent. At most 8 input pages are in flight per session. A request
// stays admitted until its ownership has ended, which is sent to the worker
// at most once:
// - its result is delivered to `consume`, and only once `consume` has
//   finished is it released as consumed;
// - a request that fails or is abandoned after its acceptance, or whose
//   `consume` fails, is released as surrendered, which leaves an accepted
//   operation to finish in the worker and a committed change in place.
// Ownership ends when the worker reports the release, or answers that it
// holds no such request or owner. Any other outcome (a refused release, an
// answer lost with the connection, a release never sent, an acceptance that
// may have happened) is never followed by another release: the request stays
// admitted, as `retained`, until the session's exit is confirmed, which ends
// everything the worker held for it. An uncertain outcome is settled once
// (`auth_resolve`), never resent; a still uncertain one is handed back to
// the worker for reconciliation by its release.
//
// Sensitive representations. Each page's workspace is cleared as soon as its
// Base64 text exists, and on every exit; request and reply frames are
// cleared by the supervisor. Not clearable, and never claimed cleared: the
// caller's own strings, the Base64 page strings and the request text built
// from them, the decoded strings of a result (a session token, a CSRF token),
// and the copies made by the JavaScript runtime, the stream and the operating
// system.

import {
  CATALOGUE_REQUESTS, CREATION_READS, HELPER_CHANGE, ISSUANCE_REQUESTS, WORKER_PROTOCOL, WorkerErrorResponse,
} from './worker-protocol.js';
import { NODE_COMMUNICATION, NativeWorkerError } from './worker-supervisor.js';

const ALLOWANCE = NODE_COMMUNICATION.authentication;
// Whole Base64 groups of whole three-byte runs, and whole code units: a page
// boundary never splits a group or a code unit, so only an input's last page
// may carry padding.
const PAGE_BYTES = (ALLOWANCE.pageCharacters / 4) * 3;
if (PAGE_BYTES % 6 !== 0) throw new Error('an authentication page must hold whole groups of whole code units');
const FIELDS = Object.freeze({
  standing: [],
  login: ['username', 'password'],
  lookup: ['token'],
  logout: ['token'],
  invalidate: [],
  password_change: ['current', 'new', 'confirmation'],
  enable: ['username', 'password', 'confirmation'],
  disable: ['username', 'current'],
  authorize: ['session', 'visitor', 'csrf'],
  csrf_prelogin: ['cookie', 'submitted'],
  csrf_visitor: ['visitor', 'submitted'],
  page_undo: ['session', 'visitor', 'submitted'],
  creation_owner: ['session', 'visitor'],
  creation_ticket_verify: ['session', 'visitor', 'ticket'],
  creation_fingerprint: ['canonical'],
});
// A keyed creation's inputs of an `authorize` request, declared after its
// evidence and paged like any other input (NAA-WP5-C-C1).
const CREATION = ['ticket', 'operation_type', 'target_scope', 'display_name', 'directory_slug'];
// The protected request types an authorization may be for, each bound to
// the one target its request names (NAA-WP5-C-C1).
const ACTIONS = new Set([
  'job_submit', 'job_cancel', 'job_proceed', 'job_query', 'job_status', 'result_read', 'report_read', 'report_release',
  'recovery_view', 'recovery_obligations', 'recovery_result',
  // The managed Backup reads (DBF-L4-WP3): application reads, no CSRF.
  'backup_list', 'backup_inspect',
  // The catalogue reads, and an owner's of its creations: application reads,
  // no CSRF. A posting helper's own, whose session evidence is the capability
  // it presents, is none of the operator's.
  ...CATALOGUE_REQUESTS, ...CREATION_READS,
  // Creation-ticket issuance (NAA-WP5-C-C2): original issuance of a
  // state-changing request or of a native form's page, and recovery; and the
  // closing of an operation.
  ...ISSUANCE_REQUESTS,
  HELPER_CHANGE,
]);
// What a request's frame carries beside its members: its type and id, and
// their separators.
const ENVELOPE = 64;
const CREDENTIAL = new Set(['login', 'password_change', 'enable', 'disable']);
// Refusals by which the worker establishes that it holds nothing of the
// request: neither the request nor its owner token exists any longer.
const ABSENT = new Set(['unknown_authentication', 'owner_unknown']);
// Query intervals while a request is pending, in milliseconds.
const POLL_MS = [0, 1, 2, 5, 10, 20, 50];

function encodedLength(bytes) {
  return Math.ceil(bytes / 3) * 4;
}

// Writes code units [from, to) of `value` into `workspace` at `at`.
function writeUnits(workspace, value, from, to, at) {
  let offset = at;
  for (let i = from; i < to; i += 1) {
    workspace.writeUInt16LE(value.charCodeAt(i), offset);
    offset += 2;
  }
  return offset;
}

// True when the worker cannot have received the request that failed with
// `err`: it answered with a refusal, the request was never sent, or it
// failed here before being handed to the connection.
function unreceived(err) {
  return err instanceof WorkerErrorResponse || err?.sent === false || err?.local === true;
}

// Runs `encode`, marking what it throws as failing before anything was sent.
function local(encode) {
  try {
    return encode();
  } catch (err) {
    throw Object.assign(err, { local: true });
  }
}

// Counted permits, granted in request order.
class Permits {
  #free;
  #waiting = [];

  constructor(count) {
    this.#free = count;
  }

  acquire() {
    if (this.#free > 0) {
      this.#free -= 1;
      return Promise.resolve();
    }
    return new Promise((resolve) => { this.#waiting.push(resolve); });
  }

  release() {
    const next = this.#waiting.shift();
    if (next) next();
    else this.#free += 1;
  }
}

const delay = (ms) => new Promise((resolve) => { setTimeout(resolve, ms); });

class AuthenticationClient {
  #connection;
  #admitted = 0;
  #credential = 0;
  #workspace = 0;
  #pages = new Permits(ALLOWANCE.pages);
  #inFlight = 0;
  // Requests whose ownership is not confirmed ended, held until the
  // session's exit is confirmed.
  #retained = new Set();
  #peaks = { admitted: 0, credential: 0, workspaceBytes: 0, pages: 0, retained: 0 };

  constructor(connection) {
    this.#connection = connection;
  }

  /** What this session's requests hold now and the most they held at once. Observation only. */
  usage() {
    return Object.freeze({
      admitted: this.#admitted,
      credential: this.#credential,
      workspaceBytes: this.#workspace,
      pages: this.#inFlight,
      retained: this.#retained.size,
      retainedCredential: [...this.#retained].filter((entry) => entry.credential).length,
      peaks: Object.freeze({ ...this.#peaks }),
    });
  }

  /** The authoritative enablement: `{ outcome: 'standing', enabled, operational }`. */
  standing(options) {
    return this.#run('standing', {}, {}, options);
  }

  /** Verifies a login from client `address`; a session's token is in the result. */
  login({ username, password, address }, options) {
    return this.#run('login', { username, password }, { address }, options);
  }

  /** Resolves a session token: `session` (with its CSRF token) or `no_session`. */
  lookup({ token }, options) {
    return this.#run('lookup', { token }, {}, options);
  }

  logout({ token }, options) {
    return this.#run('logout', { token }, {}, options);
  }

  /** Revokes every session. */
  invalidate(options) {
    return this.#run('invalidate', {}, {}, options);
  }

  enable({ username, password, confirmation }, options) {
    return this.#run('enable', { username, password, confirmation }, {}, options);
  }

  /**
   * Resolves `token` and calls `use(result, session)` while the resolution
   * is held: `session.changePassword` and `session.disable` act as the
   * session it resolved, which the worker checks, and refuse once `use` has
   * finished. Resolves with what `use` returns; the resolution is released
   * as consumed once `use` has finished.
   */
  withSession({ token }, use) {
    if (typeof use !== 'function') return Promise.reject(new TypeError('use must be a function'));
    return this.#run('lookup', { token }, {}, {
      consume: async (result, held) => {
        let open = result.outcome === 'session';
        const initiated = (operation, inputs, options) => {
          if (!open) {
            return Promise.reject(new NativeWorkerError('authentication_state', 'the session resolution is not held'));
          }
          return this.#run(operation, inputs, { session: held.auth_id, session_owner: held.owner }, options);
        };
        const session = Object.freeze({
          changePassword: ({ current, new: next, confirmation }, options) => initiated(
            'password_change', { current, new: next, confirmation }, options,
          ),
          disable: ({ username, current }, options) => initiated('disable', { username, current }, options),
        });
        try {
          return await use(result, session);
        } finally {
          open = false;
        }
      },
    });
  }

  /**
   * Resolves one request's own authority (NAA-WP5-C) and calls
   * `use(result, authority)` while it is held. `evidence` is what the web
   * request carried: its session and visitor cookies and its submitted CSRF
   * token (each a string, or absent); `action`, the one protected request
   * type it is for, and `target`, what that request will name (`{ job }`;
   * `{ submission, kind, project }` for new work; `{ job, resultSession }`
   * for a result or its report; `{ submission, operationType, scope,
   * issuance }` for an original creation-ticket issuance, `issuance`
   * `'ordinary'` or `'exclusive'`; `{ submission, operationType, scope,
   * operation }` for a recovery or a closing; `{ operationType, scope,
   * operation }` for a read of the owner's creations); and, for the
   * `job_proceed` page of a keyed creation, `creation` (`{ ticket,
   * operationType, targetScope, displayName, directorySlug }`), whose texts
   * are paged like any other input. A disabled category's intent is its two
   * names; any other type's is its canonical payload in Base64, in the place
   * of the display name, with an empty directory slug. The worker decides everything from it; nothing here is
   * trusted, and the worker refuses the authority for any other action or
   * target. When `result` is `authorized`, `authority` holds the members
   * one protected request carries (`{ authority, authority_owner }`); the
   * worker consumes the authority at that request's acceptance, so it admits
   * one request only. The resolution is released as consumed once `use` has
   * finished.
   */
  withAuthority({ session, visitor, csrf, action, target = {}, creation }, use) {
    if (typeof use !== 'function') return Promise.reject(new TypeError('use must be a function'));
    if (!ACTIONS.has(action)) return Promise.reject(new TypeError('action must be a protected request type'));
    const members = { action };
    const named = [['job', 'target_job'], ['submission', 'target_submission'], ['kind', 'target_kind'],
      ['project', 'target_project'], ['resultSession', 'target_result_session'],
      ['operationType', 'operation_type'], ['scope', 'target_scope'], ['issuance', 'target_issuance'],
      ['operation', 'target_operation']];
    for (const [name, member] of named) {
      if (target?.[name] !== undefined) members[member] = target[name];
    }
    const inputs = { session, visitor, csrf };
    const fields = [...FIELDS.authorize];
    if (creation !== undefined) {
      if (action !== 'job_proceed') return Promise.reject(new TypeError('only a job_proceed authorization carries a keyed creation'));
      const values = [creation?.ticket, creation?.operationType, creation?.targetScope, creation?.displayName, creation?.directorySlug];
      if (!values.every((value) => typeof value === 'string')) {
        return Promise.reject(new TypeError('a keyed creation names its ticket, operation type, scope and intent as strings'));
      }
      CREATION.forEach((name, at) => { inputs[name] = values[at]; });
      fields.push(...CREATION);
    }
    return this.#run('authorize', inputs, { members, fields }, {
      consume: (result, held) => use(
        result,
        result.outcome === 'authorized' ? Object.freeze({ authority: held.auth_id, authority_owner: held.owner }) : null,
      ),
    });
  }

  /**
   * Anonymous pre-login CSRF (`generateAnonCsrf`, `verifyAnonCsrf`): the form
   * token of the `cc_csrf` cookie secret `cookie` and, given `submitted`,
   * whether it is that token; without a cookie, a new secret (`secret`) and
   * its token.
   */
  preLoginCsrf({ cookie, submitted }, options) {
    return this.#run('csrf_prelogin', { cookie, submitted }, {}, options);
  }

  /** Disabled-mode visitor CSRF, as `preLoginCsrf` for the visitor cookie; refused `mode_mismatch` while authentication is enabled. */
  visitorCsrf({ visitor, submitted }, options) {
    return this.#run('csrf_visitor', { visitor, submitted }, {}, options);
  }

  /**
   * Page deletion Undo for the requester the evidence establishes (its
   * session when authentication is enabled, its visitor when disabled):
   * `step` `owner` derives its owner key; `token` the Undo token of `receipt`
   * (`{ deletionId, ownerKey, noteId, expiresAt }`), which it must own;
   * `verify` whether `submitted` is that token.
   */
  pageUndo({ session, visitor, step, receipt, submitted }, options) {
    const members = { step };
    if (receipt !== undefined) {
      Object.assign(members, {
        deletion_id: receipt.deletionId, owner_key: receipt.ownerKey, note_id: receipt.noteId, expires_at: receipt.expiresAt,
      });
    }
    return this.#run('page_undo', { session, visitor, submitted }, { members }, options);
  }

  /** The creation-operation owner key the evidence establishes, and the public installation identifier. */
  creationOwner({ session, visitor }, options) {
    return this.#run('creation_owner', { session, visitor }, {}, options);
  }

  /**
   * `verifyTicket` for the requester's own owner key: `purpose` `admit` (with
   * the application's current creation `generation`) or `recover`.
   */
  verifyCreationTicket({ session, visitor, ticket, operationType, targetScope, purpose, generation }, options) {
    const members = { operation_type: operationType, target_scope: targetScope, ticket_purpose: purpose };
    if (purpose === 'admit') members.generation = generation;
    return this.#run('creation_ticket_verify', { session, visitor, ticket }, { members }, options);
  }

  /**
   * `computeFingerprint` of `canonical` (the Buffer `encodeFingerprintFields`
   * produced) or, given `stored` (`{ version, digest }`), `fingerprintMatches`.
   */
  creationFingerprint({ operationType, canonical, stored }, options) {
    if (!Buffer.isBuffer(canonical)) return Promise.reject(new TypeError('canonical bytes are a Buffer'));
    const members = { operation_type: operationType };
    if (stored !== undefined) Object.assign(members, { stored_version: stored.version, stored_digest: stored.digest });
    return this.#run('creation_fingerprint', { canonical: canonical.toString('base64') }, { members }, options);
  }

  async #run(operation, inputs, extra, { consume = (result) => result } = {}) {
    if (!this.#connection.authentication) {
      throw Object.assign(
        new NativeWorkerError('capability_unavailable', 'the worker did not grant the authentication capability'),
        { sent: false },
      );
    }
    const names = extra.fields ?? FIELDS[operation];
    const credential = CREDENTIAL.has(operation);
    if (this.#admitted >= ALLOWANCE.requests || (credential && this.#credential >= ALLOWANCE.credentialRequests)) {
      throw Object.assign(new NativeWorkerError('busy', 'the session holds its bound of authentication requests'), { sent: false });
    }
    this.#admitted += 1;
    if (credential) this.#credential += 1;
    this.#peak('admitted', this.#admitted);
    this.#peak('credential', this.#credential);
    let held = null;
    // Whether the request's ownership has ended: nothing of it can be held
    // by the worker any longer.
    let ended = false;
    try {
      // The declaration: inputs that fit one page together go with it, in
      // field order, as far as its frame holds them beside every other
      // member; each other input is paged on its own.
      const declared = {};
      const inline = [];
      const paged = [];
      for (const name of names) {
        const value = inputs[name];
        declared[name] = typeof value === 'string' ? { units: value.length } : { value: value === undefined ? 'absent' : 'other' };
      }
      const outline = { operation, ...(names.length > 0 ? { inputs: declared } : {}), ...this.#members(operation, extra) };
      let frame = Buffer.byteLength(JSON.stringify(outline)) + ENVELOPE;
      if (frame > WORKER_PROTOCOL.maxMessageBytes) {
        // Nothing was sent: the admission ends here.
        ended = true;
        throw Object.assign(
          new NativeWorkerError('request_too_large', 'the request\'s members do not fit one frame'),
          { sent: false },
        );
      }
      let inlineChars = 0;
      for (const name of names) {
        const value = inputs[name];
        if (typeof value !== 'string') continue;
        const length = encodedLength(value.length * 2);
        if (length === 0) continue;
        // `,"data":"…"` beside the declaration.
        const added = length + 10;
        if (inlineChars + length <= ALLOWANCE.pageCharacters && frame + added <= WORKER_PROTOCOL.maxMessageBytes) {
          inlineChars += length;
          frame += added;
          inline.push(name);
        } else {
          paged.push(name);
        }
      }
      const inlineBytes = inline.reduce((bytes, name) => bytes + inputs[name].length * 2, 0);
      const begin = (workspace) => {
        const carried = { ...declared };
        let at = 0;
        for (const name of inline) {
          const value = inputs[name];
          const start = at;
          at = writeUnits(workspace, value, 0, value.length, at);
          carried[name] = { units: value.length, data: workspace.toString('base64', start, at) };
        }
        return { operation, ...(names.length > 0 ? { inputs: carried } : {}), ...this.#members(operation, extra) };
      };
      try {
        held = await this.#page(inlineBytes, begin, (fields) => this.#connection.jobRequest('auth_begin', fields));
      } catch (err) {
        // A declaration that may have been accepted is the worker's until
        // the session's exit is confirmed.
        ended = unreceived(err);
        throw err;
      }
      for (const name of paged) {
        const value = inputs[name];
        const bytes = value.length * 2;
        for (let from = 0; from < bytes; from += PAGE_BYTES) {
          const size = Math.min(PAGE_BYTES, bytes - from);
          // eslint-disable-next-line no-await-in-loop
          await this.#page(size, (workspace) => {
            writeUnits(workspace, value, from / 2, (from + size) / 2, 0);
            return { auth_id: held.auth_id, field: name, offset: (from / 3) * 4, data: workspace.toString('base64', 0, size) };
          }, (fields) => this.#connection.jobRequest('auth_input', fields, { owner: held.owner }));
        }
      }
      let result = await this.#result(held);
      if (result.outcome === 'uncertain') result = await this.#resolve(held, result);
      let out;
      try {
        out = await consume(result, Object.freeze({ auth_id: held.auth_id, owner: held.owner }));
      } catch (err) {
        ended = await this.#end(held, 'surrendered');
        held = null;
        throw err;
      }
      // The result was consumed: what the caller acted on stands, whatever
      // the release's own fate.
      ended = await this.#end(held, 'consumed');
      held = null;
      return out;
    } catch (err) {
      if (held !== null) ended = await this.#end(held, 'surrendered');
      throw err;
    } finally {
      if (ended) this.#return(credential);
      else this.#retain(operation, credential);
    }
  }

  // The members a declaration carries beside its inputs.
  #members(operation, extra) {
    const members = {};
    if (operation === 'login' && typeof extra.address === 'string') members.address = extra.address;
    if (extra.session !== undefined) {
      members.session = extra.session;
      members.session_owner = extra.session_owner;
    }
    if (extra.members !== undefined) Object.assign(members, extra.members);
    return members;
  }

  // Runs `request(encode(workspace))` holding one of the session's page
  // permits when it carries `bytes` of input: the workspace exists only
  // under the permit, and is cleared once `encode` has made its text, before
  // the request is sent. A failure before the request is sent is marked
  // `local`.
  async #page(bytes, encode, request) {
    if (bytes === 0) return request(local(() => encode(null)));
    await this.#pages.acquire();
    this.#inFlight += 1;
    this.#peak('pages', this.#inFlight);
    try {
      let workspace = null;
      let fields;
      try {
        fields = local(() => {
          workspace = Buffer.alloc(bytes);
          this.#workspace += bytes;
          this.#peak('workspaceBytes', this.#workspace);
          return encode(workspace);
        });
      } finally {
        if (workspace !== null) {
          workspace.fill(0);
          workspace = null;
          this.#workspace -= bytes;
        }
      }
      return await request(fields);
    } finally {
      this.#inFlight -= 1;
      this.#pages.release();
    }
  }

  async #result(held) {
    for (let attempt = 0; ; attempt += 1) {
      // eslint-disable-next-line no-await-in-loop
      const reply = await this.#connection.jobRequest('auth_query', { auth_id: held.auth_id }, { owner: held.owner });
      if (reply.state === 'completed') return reply.result;
      // eslint-disable-next-line no-await-in-loop
      await delay(POLL_MS[Math.min(attempt, POLL_MS.length - 1)]);
    }
  }

  // Settles an uncertain outcome once, by reconciliation in the worker; a
  // refusal to settle now leaves the uncertain result as it was.
  async #resolve(held, uncertain) {
    try {
      await this.#connection.jobRequest('auth_resolve', { auth_id: held.auth_id }, { owner: held.owner });
    } catch (err) {
      if (err instanceof WorkerErrorResponse) return uncertain;
      throw err;
    }
    return this.#result(held);
  }

  // Sends the request's one release. True when its ownership has ended: the
  // worker reported the release, or that it holds no such request or owner.
  // Never throws and never sends another release: a refused, unsent or
  // unanswered release leaves the request retained.
  async #end(held, how) {
    try {
      await this.#connection.jobRequest('auth_release', { auth_id: held.auth_id, how }, { owner: held.owner });
      return true;
    } catch (err) {
      return err instanceof WorkerErrorResponse && ABSENT.has(err.code);
    }
  }

  #return(credential) {
    this.#admitted -= 1;
    if (credential) this.#credential -= 1;
  }

  // Keeps an admission whose ownership did not end until the session's exit
  // is confirmed: only then can nothing of it remain in the worker.
  #retain(operation, credential) {
    const entry = { operation, credential };
    this.#retained.add(entry);
    this.#peak('retained', this.#retained.size);
    const { exited } = this.#connection;
    if (typeof exited?.then !== 'function') return;
    exited.then(() => {
      this.#retained.delete(entry);
      this.#return(credential);
    }, () => {});
  }

  #peak(name, value) {
    if (value > this.#peaks[name]) this.#peaks[name] = value;
  }
}

const clients = new WeakMap();

/**
 * The authentication client of `connection`, a session started with
 * `authentication: true`: one per session, so its bounds are the session's.
 */
export function authenticationClient(connection) {
  let client = clients.get(connection);
  if (client === undefined) {
    client = new AuthenticationClient(connection);
    clients.set(connection, client);
  }
  return client;
}
