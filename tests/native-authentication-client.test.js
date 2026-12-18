// Client-side contracts of the typed authentication client against a scripted
// connection: exact incremental page encoding without any aggregate input
// bound, page workspaces held only under a page permit and cleared, and
// request ownership that ends only on a confirmed release or the session's
// confirmed exit. The worker's own behaviour is verified connected
// (tests/native-qualification/authentication-communication.mjs).
import { afterEach, describe, expect, it, vi } from 'vitest';
import { authenticationClient } from '../src/native/authentication-client.js';
import { WorkerErrorResponse } from '../src/native/worker-protocol.js';
import { NODE_COMMUNICATION, NativeWorkerError } from '../src/native/worker-supervisor.js';

const { authentication: allowance } = NODE_COMMUNICATION;
const PAGE_BYTES = (allowance.pageCharacters / 4) * 3;
const PAGE_UNITS = PAGE_BYTES / 2;

const codeUnits = (text) => Array.from({ length: text.length }, (_, i) => text.charCodeAt(i));
function fromUnits(list) {
  let text = '';
  for (let at = 0; at < list.length; at += 4096) text += String.fromCharCode(...list.slice(at, at + 4096));
  return text;
}
// A string of `length` units with unpaired surrogates on both sides of
// every page boundary and at its end.
function boundary(length) {
  const list = Array.from({ length }, (_, i) => 0x41 + (i % 26));
  for (let at = PAGE_UNITS; at < length; at += PAGE_UNITS) {
    list[at - 1] = 0xD800;
    list[at] = 0xDC00 + (at % 7);
    if (at + 1 < length) list[at + 1] = 0xD801;
  }
  list[length - 1] = 0xDBFF;
  return fromUnits(list);
}

// A scripted worker: assembles declared inputs from their pages, answers
// queries with the decoded inputs, and releases. `script` overrides an
// exchange by returning a promise, or nothing to answer as usual.
function connection(script = () => undefined) {
  let confirm;
  const exited = new Promise((resolve) => { confirm = resolve; });
  const requests = new Map();
  const log = [];
  let next = 0;
  const answer = (type, fields, options) => {
    if (type === 'auth_begin') {
      next += 1;
      const inputs = {};
      for (const [name, declared] of Object.entries(fields.inputs ?? {})) {
        inputs[name] = declared.units === undefined ? declared : { units: declared.units, text: declared.data ?? '', pages: [] };
      }
      const request = { operation: fields.operation, inputs, owner: String(1000 + next), fields };
      requests.set(next, request);
      return { state: 'assembling', auth_id: next, owner: request.owner };
    }
    const request = requests.get(fields.auth_id);
    if (!request || options?.owner !== request.owner) {
      throw new WorkerErrorResponse({ code: 'owner_unknown', message: 'no such owner', id: 0 });
    }
    if (type === 'auth_input') {
      const input = request.inputs[fields.field];
      if (fields.offset !== input.text.length) throw new WorkerErrorResponse({ code: 'authentication_input', message: 'offset', id: 0 });
      input.text += fields.data;
      input.pages.push(fields.data);
      return { state: 'assembling', auth_id: fields.auth_id };
    }
    if (type === 'auth_query') {
      const decoded = {};
      for (const [name, input] of Object.entries(request.inputs)) {
        if (input.units === undefined) continue;
        const bytes = Buffer.from(input.text, 'base64');
        decoded[name] = Array.from({ length: bytes.length / 2 }, (_, i) => bytes.readUInt16LE(i * 2));
      }
      return { state: 'completed', auth_id: fields.auth_id, result: { outcome: request.operation === 'lookup' ? 'session' : 'echo', decoded } };
    }
    if (type === 'auth_release') {
      requests.delete(fields.auth_id);
      return { state: 'released', auth_id: fields.auth_id, how: fields.how };
    }
    throw new Error(`unexpected ${type}`);
  };
  return {
    authentication: true,
    exited,
    confirmExit: () => confirm({ code: 0 }),
    log,
    requests,
    jobRequest(type, fields, options) {
      log.push({ type, fields: { ...fields }, owner: options?.owner });
      const scripted = script(type, fields, log);
      if (scripted !== undefined) return scripted;
      return new Promise((resolve) => { setImmediate(resolve); }).then(() => answer(type, fields, options));
    },
  };
}

const releases = (conn) => conn.log.filter((entry) => entry.type === 'auth_release').map((entry) => entry.fields.how);
const settle = () => new Promise((resolve) => { setImmediate(resolve); });

afterEach(() => { vi.restoreAllMocks(); });

describe('input encoding (WP5-B-R1-F01)', () => {
  it('carries inputs beyond any aggregate bound exactly, unpaired surrogates at page boundaries included', async () => {
    const conn = connection();
    const client = authenticationClient(conn);
    const username = 'operator.one';
    const current = boundary(102_448 - username.length);
    const result = await client.withSession({ token: 't' }, (resolution, session) => session.disable({ username, current }));
    expect(result.decoded.username).toEqual(codeUnits(username));
    expect(result.decoded.current).toEqual(codeUnits(current));
    const begun = conn.log.filter((entry) => entry.type === 'auth_begin').at(-1).fields;
    expect(begun.inputs).toEqual({ username: { units: username.length, data: expect.any(String) }, current: { units: current.length } });
    for (const huge of [boundary(102_385), boundary(150_001)]) {
      // eslint-disable-next-line no-await-in-loop
      const enabled = await client.enable({ username: 'a', password: huge, confirmation: huge });
      expect(enabled.decoded.password).toEqual(codeUnits(huge));
      expect(enabled.decoded.confirmation).toEqual(codeUnits(huge));
    }
  });

  it('pages whole groups at increasing offsets, padding only the last page', async () => {
    const conn = connection();
    const client = authenticationClient(conn);
    const password = boundary(3 * PAGE_UNITS + 1);
    await client.login({ username: 'u', password, address: '192.0.2.1' });
    const pages = conn.log.filter((entry) => entry.type === 'auth_input').map((entry) => entry.fields);
    expect(pages.map((page) => page.offset)).toEqual([0, 1, 2, 3].map((n) => n * allowance.pageCharacters));
    expect(pages.slice(0, 3).every((page) => page.data.length === allowance.pageCharacters && !page.data.includes('='))).toBe(true);
    expect(pages[3].data).toMatch(/^[A-Za-z0-9+/]{3}=$/);
    expect(pages.every((page) => page.field === 'password')).toBe(true);
  });

  it('keeps field boundaries: fields that fit one page go inline, each other field is paged on its own', async () => {
    const conn = connection();
    const client = authenticationClient(conn);
    const fields = { current: boundary(10_000), new: boundary(10_000), confirmation: boundary(25_000) };
    const changed = await client.withSession({ token: 't' }, (resolution, session) => session.changePassword(fields));
    for (const name of Object.keys(fields)) expect(changed.decoded[name]).toEqual(codeUnits(fields[name]));
    const begun = conn.log.filter((entry) => entry.type === 'auth_begin').at(-1).fields.inputs;
    expect(Object.keys(begun).filter((name) => 'data' in begun[name])).toEqual(['current']);
    const paged = conn.log.filter((entry) => entry.type === 'auth_input').map((entry) => entry.fields.field);
    expect(paged).toEqual(['new', 'confirmation', 'confirmation']);
    const empty = await client.login({ username: '', password: undefined, address: 'a' });
    expect(conn.log.filter((entry) => entry.type === 'auth_begin').at(-1).fields.inputs)
      .toEqual({ username: { units: 0 }, password: { value: 'absent' } });
    expect(empty.decoded.username).toEqual([]);
  });

  it('encodes one page at a time into a workspace of at most 36,864 bytes, cleared before the page is sent', async () => {
    const workspaces = [];
    const allocate = Buffer.alloc;
    vi.spyOn(Buffer, 'alloc').mockImplementation((size, ...rest) => {
      const buffer = allocate.call(Buffer, size, ...rest);
      workspaces.push(buffer);
      return buffer;
    });
    const written = [];
    const conn = connection((type) => {
      if (type === 'auth_input' || type === 'auth_begin') written.push(workspaces.at(-1).every((byte) => byte === 0));
      return undefined;
    });
    const client = authenticationClient(conn);
    const password = boundary(5 * PAGE_UNITS);
    await client.login({ username: 'operator.one', password, address: 'a' });
    vi.restoreAllMocks();
    expect(workspaces.length).toBe(6);
    expect(Math.max(...workspaces.map((buffer) => buffer.length))).toBe(PAGE_BYTES);
    expect(workspaces.every((buffer) => buffer.every((byte) => byte === 0))).toBe(true);
    expect(written).toEqual([true, true, true, true, true, true]);
    expect(client.usage().peaks.workspaceBytes).toBe(PAGE_BYTES);
    expect(client.usage().workspaceBytes).toBe(0);
  });

  it('takes a workspace only under one of the 8 page permits, and clears it when encoding fails', async () => {
    const gates = [];
    const conn = connection((type) => {
      if (type !== 'auth_input') return undefined;
      return new Promise((resolve) => { gates.push(resolve); }).then(() => ({ state: 'assembling' }));
    });
    const client = authenticationClient(conn);
    const pending = Array.from({ length: 12 }, () => client.lookup({ token: boundary(2 * PAGE_UNITS) }));
    for (let i = 0; i < 20; i += 1) await settle(); // eslint-disable-line no-await-in-loop
    expect(client.usage().pages).toBe(allowance.pages);
    expect(client.usage().workspaceBytes).toBe(0);
    for (let round = 0; round < 500 && (gates.length > 0 || client.usage().pages > 0); round += 1) {
      gates.splice(0).forEach((open) => open());
      await settle(); // eslint-disable-line no-await-in-loop
    }
    await Promise.all(pending);
    expect(client.usage().peaks.pages).toBe(allowance.pages);
    expect(client.usage().peaks.workspaceBytes).toBeLessThanOrEqual(allowance.pages * PAGE_BYTES);

    const cleared = [];
    const allocate = Buffer.alloc;
    vi.spyOn(Buffer, 'alloc').mockImplementation((size, ...rest) => {
      const buffer = allocate.call(Buffer, size, ...rest);
      cleared.push(buffer);
      return buffer;
    });
    vi.spyOn(Buffer.prototype, 'toString').mockImplementationOnce(function failing() {
      this.fill(0x5a);
      throw new Error('an encoding failure');
    });
    const quiet = connection();
    const other = authenticationClient(quiet);
    await expect(other.login({ username: 'u', password: 'secret', address: 'a' })).rejects.toThrow('an encoding failure');
    vi.restoreAllMocks();
    expect(cleared.length).toBe(1);
    expect(cleared[0].every((byte) => byte === 0)).toBe(true);
    expect(quiet.log).toEqual([]);
    expect(other.usage()).toMatchObject({ admitted: 0, credential: 0, workspaceBytes: 0, pages: 0, retained: 0 });
  });
});

describe('request ownership (N2)', () => {
  it('releases a consumed result once and returns its admission', async () => {
    const conn = connection();
    const client = authenticationClient(conn);
    const result = await client.lookup({ token: 't' });
    expect(result.outcome).toBe('session');
    expect(releases(conn)).toEqual(['consumed']);
    expect(client.usage()).toMatchObject({ admitted: 0, retained: 0 });
  });

  it('surrenders a result whose consumer failed, once, and returns its admission when the release is confirmed', async () => {
    const conn = connection();
    const client = authenticationClient(conn);
    await expect(client.lookup({ token: 't' }, { consume: () => { throw new Error('the consumer failed'); } }))
      .rejects.toThrow('the consumer failed');
    expect(releases(conn)).toEqual(['surrendered']);
    expect(client.usage()).toMatchObject({ admitted: 0, retained: 0 });
  });

  const refusedRelease = (code) => (type) => (type === 'auth_release'
    ? Promise.reject(new WorkerErrorResponse({ code, message: 'refused', id: 0 })) : undefined);

  it.each([
    ['a definite refusal', refusedRelease('authentication_state')],
    ['an uncertain answer', (type) => (type === 'auth_release' ? Promise.reject(new NativeWorkerError('connection_lost', 'lost')) : undefined)],
    ['a release never sent', (type) => (type === 'auth_release'
      ? Promise.reject(Object.assign(new NativeWorkerError('not_sent', 'never sent'), { sent: false })) : undefined)],
  ])('keeps a consumed result admitted after %s, without a surrender, until the exit is confirmed', async (name, script) => {
    const conn = connection(script);
    const client = authenticationClient(conn);
    const result = await client.withSession({ token: 't' }, (resolution, session) => session.changePassword({
      current: 'old', new: 'next one', confirmation: 'next one',
    }));
    expect(result.outcome).toBe('echo');
    expect(releases(conn)).toEqual(['consumed', 'consumed']);
    expect(client.usage()).toMatchObject({ admitted: 2, credential: 1, retained: 2 });
    await settle();
    expect(client.usage().admitted).toBe(2);
    conn.confirmExit();
    await settle();
    expect(client.usage()).toMatchObject({ admitted: 0, credential: 0, retained: 0 });
  });

  it.each(['unknown_authentication', 'owner_unknown'])('ends ownership when the release answers %s', async (code) => {
    const conn = connection(refusedRelease(code));
    const client = authenticationClient(conn);
    expect((await client.lookup({ token: 't' })).outcome).toBe('session');
    expect(releases(conn)).toEqual(['consumed']);
    expect(client.usage()).toMatchObject({ admitted: 0, retained: 0 });
  });

  it('surrenders once after a failure following acceptance, and retains an unconfirmed surrender', async () => {
    const failing = connection((type) => (type === 'auth_query'
      ? Promise.reject(new WorkerErrorResponse({ code: 'authentication_state', message: 'x', id: 0 })) : undefined));
    const client = authenticationClient(failing);
    await expect(client.login({ username: 'u', password: 'p', address: 'a' })).rejects.toMatchObject({ code: 'authentication_state' });
    expect(releases(failing)).toEqual(['surrendered']);
    expect(client.usage()).toMatchObject({ admitted: 0, credential: 0, retained: 0 });

    const lost = new NativeWorkerError('connection_lost', 'the connection ended');
    const broken = connection((type) => (type === 'auth_query' || type === 'auth_release' ? Promise.reject(lost) : undefined));
    const other = authenticationClient(broken);
    await expect(other.login({ username: 'u', password: 'p', address: 'a' })).rejects.toBe(lost);
    expect(releases(broken)).toEqual(['surrendered']);
    expect(other.usage()).toMatchObject({ admitted: 1, credential: 1, retained: 1 });
  });

  it('retains a declaration that may have been accepted, and not one refused or never sent', async () => {
    const outcomes = [
      [new WorkerErrorResponse({ code: 'authentication_busy', message: 'busy', id: 0 }), 0],
      [Object.assign(new NativeWorkerError('not_sent', 'never sent'), { sent: false }), 0],
      [new NativeWorkerError('connection_lost', 'possibly received'), 1],
    ];
    for (const [error, retained] of outcomes) {
      const conn = connection((type) => (type === 'auth_begin' ? Promise.reject(error) : undefined));
      const client = authenticationClient(conn);
      // eslint-disable-next-line no-await-in-loop
      await expect(client.standing()).rejects.toBe(error);
      expect(releases(conn)).toEqual([]);
      expect(client.usage()).toMatchObject({ admitted: retained, retained });
    }
  });

  it('counts retained requests against the bounds until the exit is confirmed; an unconfirmed exit keeps them', async () => {
    const conn = connection((type) => (type === 'auth_release' ? Promise.reject(new NativeWorkerError('connection_lost', 'lost')) : undefined));
    delete conn.exited;
    const client = authenticationClient(conn);
    for (let i = 0; i < allowance.requests; i += 1) {
      // eslint-disable-next-line no-await-in-loop
      await client.standing();
    }
    expect(client.usage()).toMatchObject({ admitted: allowance.requests, retained: allowance.requests });
    await expect(client.standing()).rejects.toMatchObject({ code: 'busy', sent: false });
    await settle();
    expect(client.usage().retained).toBe(allowance.requests);
  });
});


describe('request-bound authority (NAA-WP5-C-C1)', () => {
  const authorized = (type, fields, log) => {
    if (type !== 'auth_query') return undefined;
    const begun = log.find((entry) => entry.type === 'auth_begin' && entry.fields.operation === 'authorize');
    if (!begun) return undefined;
    return Promise.resolve({ state: 'completed', auth_id: fields.auth_id, result: { outcome: 'authorized', principal: 'operator', action: begun.fields.action, creation: true } });
  };
  const creation = { ticket: 'cco1.a.b', operationType: 'projects.asset-category.disabled.create', targetScope: 'project:7:asset-categories', displayName: 'Drafts', directorySlug: 'drafts' };

  it('declares the request\'s own evidence, its action and target, and lends the authority to one use', async () => {
    const conn = connection(authorized);
    const client = authenticationClient(conn);
    const lent = await client.withAuthority(
      { session: 'tok', csrf: 'c', action: 'job_cancel', target: { job: 41 } },
      (result, authority) => ({ result, authority }),
    );
    const begin = conn.log.find((entry) => entry.type === 'auth_begin').fields;
    expect(begin).toMatchObject({ operation: 'authorize', action: 'job_cancel', target_job: 41 });
    expect(Object.keys(begin)).not.toContain('purpose');
    expect(Object.keys(begin.inputs)).toEqual(['session', 'visitor', 'csrf']);
    expect(begin.inputs.visitor).toEqual({ value: 'absent' });
    expect(begin.inputs.session.units).toBe(3);
    expect(lent.result).toMatchObject({ outcome: 'authorized', action: 'job_cancel' });
    expect(lent.authority).toEqual({ authority: 1, authority_owner: '1001' });
    expect(releases(conn)).toEqual(['consumed']);
    expect(client.usage()).toMatchObject({ admitted: 0, retained: 0 });
  });

  it('names a creation-ticket issuance\'s exact target as members, never as evidence (NAA-WP5-C-C2)', async () => {
    const conn = connection(authorized);
    const client = authenticationClient(conn);
    await client.withAuthority(
      { session: 'tok', action: 'creation_prepare', target: { submission: 5, operationType: 'notes.page.create', scope: 'book:3', issuance: 'exclusive' } },
      (result) => result,
    );
    await client.withAuthority(
      { session: 'tok', csrf: 'c', action: 'creation_recover', target: { submission: 6, operationType: 'settings.tag.create', scope: 'tags', operation: 'ab'.repeat(16) } },
      (result) => result,
    );
    const [prepare, recover] = conn.log.filter((entry) => entry.type === 'auth_begin').map((entry) => entry.fields);
    expect(prepare).toMatchObject({ action: 'creation_prepare', target_submission: 5, operation_type: 'notes.page.create', target_scope: 'book:3', target_issuance: 'exclusive' });
    expect(recover).toMatchObject({ action: 'creation_recover', target_submission: 6, target_operation: 'ab'.repeat(16) });
    expect(Object.keys(recover)).not.toContain('target_issuance');
    expect(Object.keys(prepare.inputs)).toEqual(['session', 'visitor', 'csrf']);
    expect(releases(conn)).toEqual(['consumed', 'consumed']);
  });

  it('carries a keyed creation as declared inputs, never as members, and pages an intent beyond one frame exactly', async () => {
    const conn = connection(authorized);
    const client = authenticationClient(conn);
    // Escaped and non-ASCII text, an unpaired surrogate at a page boundary,
    // and more units than one frame could carry.
    const displayName = `"\\</é>${boundary(3 * PAGE_UNITS + 7)}`;
    await client.withAuthority(
      { session: 'tok', csrf: 'c', action: 'job_proceed', target: { job: 9 }, creation: { ...creation, displayName } },
      (result) => result,
    );
    const begin = conn.log.find((entry) => entry.type === 'auth_begin').fields;
    expect(Object.keys(begin.inputs)).toEqual(['session', 'visitor', 'csrf', 'ticket', 'operation_type', 'target_scope', 'display_name', 'directory_slug']);
    for (const member of ['ticket', 'operation_type', 'target_scope', 'display_name', 'directory_slug', 'purpose']) {
      expect(Object.keys(begin)).not.toContain(member);
    }
    expect(begin.inputs.display_name).toEqual({ units: displayName.length });
    const pages = conn.log.filter((entry) => entry.type === 'auth_input' && entry.fields.field === 'display_name');
    expect(pages.length).toBe(4);
    const units = Buffer.from(pages.map((page) => page.fields.data).join(''), 'base64');
    const decoded = Array.from({ length: units.length / 2 }, (_, i) => units.readUInt16LE(i * 2));
    expect(decoded).toEqual(codeUnits(displayName));
    expect(begin.inputs.ticket.data).toBe(Buffer.from('cco1.a.b', 'utf16le').toString('base64'));
    expect(JSON.stringify(begin).length).toBeLessThanOrEqual(64 * 1024);
    expect(releases(conn)).toEqual(['consumed']);
  });

  it('lends no authority when the worker established none, and still releases once', async () => {
    const conn = connection();
    const client = authenticationClient(conn);
    const lent = await client.withAuthority({ session: 'tok', action: 'report_read' }, (result, authority) => authority);
    expect(lent).toBeNull();
    expect(releases(conn)).toEqual(['consumed']);
  });

  it('refuses an unknown action, a misplaced or incomplete creation, and members beyond one frame before anything is sent', async () => {
    const conn = connection();
    const client = authenticationClient(conn);
    await expect(client.withAuthority({ session: 'tok', action: 'write' }, () => null)).rejects.toThrow(TypeError);
    await expect(client.withAuthority({ session: 'tok', action: 'job_submit', creation }, () => null)).rejects.toThrow(TypeError);
    await expect(client.withAuthority({ session: 'tok', action: 'job_proceed', creation: { ticket: 't' } }, () => null)).rejects.toThrow(TypeError);
    await expect(client.withAuthority({ session: 'tok', action: 'job_submit', target: { project: 'p'.repeat(70_000) } }, () => null))
      .rejects.toMatchObject({ code: 'request_too_large', sent: false });
    expect(conn.log).toEqual([]);
    expect(client.usage()).toMatchObject({ admitted: 0, retained: 0 });
  });

  it('keeps an inline input only where its whole frame contribution fits beside every other member', async () => {
    const conn = connection();
    const client = authenticationClient(conn);
    // A target that leaves five bytes of the frame (beside the client's
    // 64-byte envelope allowance) has no room for the session text inline.
    const outline = (project) => JSON.stringify({
      operation: 'authorize',
      inputs: { session: { units: 3 }, visitor: { value: 'absent' }, csrf: { units: 1 } },
      action: 'job_submit',
      target_project: project,
    }).length;
    const project = 'p'.repeat(64 * 1024 - 64 - outline('') - 5);
    await client.withAuthority({ session: 'tok', csrf: 'c', action: 'job_submit', target: { project } }, () => null);
    const begin = conn.log.find((entry) => entry.type === 'auth_begin').fields;
    expect('data' in begin.inputs.session).toBe(false);
    expect(Buffer.byteLength(JSON.stringify(begin))).toBeLessThanOrEqual(64 * 1024);
    expect(conn.log.filter((entry) => entry.type === 'auth_input').map((entry) => entry.fields.field)).toEqual(['session', 'csrf']);
  });
});

describe('fixed-purpose derivations (NAA-WP5-C-C1)', () => {
  it('declares each fixed purpose with its own inputs and members only', async () => {
    const conn = connection();
    const client = authenticationClient(conn);
    await client.preLoginCsrf({ cookie: 'k', submitted: 's' });
    await client.visitorCsrf({ visitor: 'v' });
    await client.pageUndo({ session: 'tok', step: 'token', receipt: { deletionId: 3, ownerKey: 'o', noteId: 4, expiresAt: 5 } });
    await client.creationOwner({ visitor: 'v' });
    await client.verifyCreationTicket({ session: 'tok', ticket: 't', operationType: 'op', targetScope: 'sc', purpose: 'admit', generation: 2 });
    await client.creationFingerprint({ operationType: 'op', canonical: Buffer.from([1, 2, 3]), stored: { version: 1, digest: 'd' } });
    const begun = conn.log.filter((entry) => entry.type === 'auth_begin').map((entry) => entry.fields);
    expect(begun.map((fields) => [fields.operation, Object.keys(fields.inputs)])).toEqual([
      ['csrf_prelogin', ['cookie', 'submitted']],
      ['csrf_visitor', ['visitor', 'submitted']],
      ['page_undo', ['session', 'visitor', 'submitted']],
      ['creation_owner', ['session', 'visitor']],
      ['creation_ticket_verify', ['session', 'visitor', 'ticket']],
      ['creation_fingerprint', ['canonical']],
    ]);
    expect(begun[1].inputs.submitted).toEqual({ value: 'absent' });
    expect(begun[2]).toMatchObject({ step: 'token', deletion_id: 3, owner_key: 'o', note_id: 4, expires_at: 5 });
    expect(begun[4]).toMatchObject({ operation_type: 'op', target_scope: 'sc', ticket_purpose: 'admit', generation: 2 });
    expect(begun[5]).toMatchObject({ operation_type: 'op', stored_version: 1, stored_digest: 'd' });
    expect(Buffer.from(Buffer.from(begun[5].inputs.canonical.data, 'base64').toString('utf16le'), 'base64')).toEqual(Buffer.from([1, 2, 3]));
    expect(releases(conn)).toEqual(Array(6).fill('consumed'));
    await expect(client.creationFingerprint({ operationType: 'op', canonical: 'not bytes' })).rejects.toThrow(TypeError);
    expect(client.usage()).toMatchObject({ admitted: 0, retained: 0 });
  });
});
