// WP04A-F3 — the shared creation controller's handling of (1) the server's
// typed exclusive-issuance refusal (409 CREATION_UNRESOLVED) and (2) a
// rendered native form's operation association kept through enhanced
// takeover. Deterministic: every request is a barrier the test answers.
import { describe, expect, it } from 'vitest';
import {
  CREATION_DISCOVERY_STATES as D,
  CREATION_MESSAGES as M,
  CREATION_STATES as S,
  CREATION_STORAGE_KEY,
  createCreationOperationRegistry,
  runCreationAction,
} from '../src/static/client/creation-operation.js';
import {
  committedPayload, createFakeWindow, createHost, flush, issuedPayload, MemoryStorage,
} from './helpers/creation-client-harness.js';

const TYPE = 'fixture.widget.create';
const SCOPE = 'fixture-shelf:1';
const OP1 = 'a'.repeat(32);
const OP2 = 'b'.repeat(32);
const OP3 = 'c'.repeat(32);
const RTICKET = 'ccr1.recovered.mac';

function setup({ dirty = false, allowCreateAnother = true } = {}) {
  const memory = new MemoryStorage();
  const win = createFakeWindow({ storage: memory });
  const registry = createCreationOperationRegistry(win, { now: () => 1_800_000_000_000 });
  const host = createHost({ entries: [['title', 'Original A'], ['parts', 'a']] });
  host.adapter.requiresDiscovery = true;
  host.adapter.draftDirty = () => dirty;
  host.allowCreateAnother = allowCreateAnother;
  const session = registry.session('notes:widget', { operationType: TYPE, scope: SCOPE });
  session.attach(host.adapter);
  return { win, registry, host, session, memory };
}

const listed = (operations, counts = { accepted: 0, unused: 0 }) => ({ status: 'ok', creation: { disposition: 'listed', operations, nextCursor: null, counts } });
const unusedRow = (id) => ({ operationId: id, category: 'unused', rank: 1, issuedAt: 1_800_000_000_000, state: 'issued', currentTimeline: true });
const refusal = (counts = { accepted: 0, unused: 1 }) => ({
  status: 'error', code: 'CREATION_UNRESOLVED', message: 'An earlier submission here is not resolved yet, so nothing new was started.',
  creation: { disposition: 'unresolved', operationType: TYPE, scope: SCOPE, counts },
});
const recovered = (disposition, extra = {}) => ({ status: 'ok', creation: { disposition, operationId: OP1, ...extra } });
const issuances = (t) => t.win.calls.filter((call) => call.url === '/creation-operations' && call.method === 'POST');
const domainPosts = (t) => t.win.calls.filter((call) => call.url === '/fixture/shelves/1/widgets');
const recovers = (t) => t.win.calls.filter((call) => call.url === '/creation-operations/recover');
const ids = (view) => view.actions.map((a) => a.id);

describe('WP04A-F3 — typed exclusive-issuance refusal', () => {
  it('cached clearance: the 409 refusal issues and sends nothing, keeps the draft, re-reads the listing and fences until an intentional Create', async () => {
    const t = setup();
    const discovery = t.session.discover();
    (await t.win.untilCalls(1)).respond(200, listed([]));
    expect(await discovery).toMatchObject({ state: D.COMPLETE });
    // K1 is prepared natively elsewhere; this form's clearance is stale.
    const pressed = t.session.submit();
    const issue = await t.win.untilCalls(2);
    expect(issue.url).toBe('/creation-operations');
    issue.respond(409, refusal());
    expect(await pressed).toEqual({ kind: 'undispatched', reason: 'issuance-unresolved' });
    expect(t.host.undispatched).toEqual(['issuanceUnresolved']);
    expect(t.session.current).toBeNull();
    expect(t.host.draft).toEqual([['title', 'Original A'], ['parts', 'a']]);
    expect(domainPosts(t)).toHaveLength(0);
    // Discovery runs again (never blindly retrying issuance) and offers K1.
    expect(t.session.discoveryState()).toBe(D.PENDING);
    (await t.win.untilCalls(3)).respond(200, listed([unusedRow(OP1)], { accepted: 0, unused: 1 }));
    await flush();
    expect(t.session.discoveryState()).toBe(D.UNRESOLVED);
    const view = t.session.view();
    expect(view.state).toBe('candidates');
    expect(view.messages).toEqual([M.candidatesOne, M.candidatesFenced]);
    // Another Create stays refused locally while K1 is offered.
    expect(await t.session.submit()).toMatchObject({ kind: 'refused', reason: 'unresolved-candidates' });
    expect(issuances(t)).toHaveLength(1);
    expect(domainPosts(t)).toHaveLength(0);
  });

  it('a refusal whose rediscovery finds nothing left still sends nothing by itself; only the next Create issues', async () => {
    const t = setup();
    const discovery = t.session.discover();
    (await t.win.untilCalls(1)).respond(200, listed([]));
    await discovery;
    const pressed = t.session.submit();
    (await t.win.untilCalls(2)).respond(409, refusal());
    await pressed;
    (await t.win.untilCalls(3)).respond(200, listed([]));
    await flush();
    expect(t.session.discoveryState()).toBe(D.COMPLETE);
    expect(t.win.calls).toHaveLength(3);
    const again = t.session.submit();
    (await t.win.untilCalls(4)).respond(201, issuedPayload(OP2));
    (await t.win.untilCalls(5)).respond(201, committedPayload(OP2));
    expect(await again).toMatchObject({ kind: 'created' });
    expect(issuances(t)).toHaveLength(2);
    expect(domainPosts(t)).toHaveLength(1);
  });

  it('a 409 without the typed contract is an ordinary issuance failure, never treated as issued', async () => {
    const t = setup();
    const discovery = t.session.discover();
    (await t.win.untilCalls(1)).respond(200, listed([]));
    await discovery;
    const pressed = t.session.submit();
    (await t.win.untilCalls(2)).respond(409, { status: 'error', creation: { disposition: 'unresolved' } });
    expect(await pressed).toMatchObject({ kind: 'undispatched', reason: 'issuance-failed' });
    expect(t.host.undispatched).toEqual(['issueFailed']);
    await flush();
    expect(t.win.calls).toHaveLength(2);
  });
});

describe('WP04A-F3 — native operation association', () => {
  it('a committed associated operation is recovered by its own read: result shown, ordinary Create refused, Create another is explicit and still fenced by the server', async () => {
    const t = setup();
    t.session.associate(OP1);
    expect(t.session.association).toBe(OP1);
    const discovery = t.session.discover();
    const read = await t.win.untilCalls(1);
    expect(read.url).toBe('/creation-operations/recover');
    expect(JSON.parse(read.body)).toEqual({ operationType: TYPE, scope: SCOPE, operationId: OP1 });
    read.respond(200, recovered('committed', { result: { state: 'available', result: { widgetId: 7 }, location: '/fixture/widgets/7' } }));
    (await t.win.untilCalls(2)).respond(200, listed([]));
    await discovery;
    expect(t.session.association).toBeNull();
    expect(t.session.current).toMatchObject({ operationId: OP1, state: S.CREATED, associated: true, intent: null });
    const view = t.session.view();
    expect(view.messages).toEqual([M.createdAssociated]);
    expect(ids(view)).toEqual(['view', 'create-another', 'all']);
    expect(view.actions[0].href).toBe('/fixture/widgets/7');
    // Ordinary Create: refused; nothing issued; the draft stays.
    expect(await t.session.submit()).toMatchObject({ kind: 'refused', reason: 'explicit-create-another-required' });
    expect(issuances(t)).toHaveLength(0);
    // Explicit Create another, refused by the server fence: the created
    // original is shown again and nothing is sent.
    const another = runCreationAction(t.session, 'create-another');
    (await t.win.untilCalls(3)).respond(409, refusal());
    expect(await another).toMatchObject({ kind: 'undispatched', reason: 'issuance-unresolved' });
    expect(t.session.current).toMatchObject({ operationId: OP1, state: S.CREATED });
    (await t.win.untilCalls(4)).respond(200, listed([unusedRow(OP3)], { accepted: 0, unused: 1 }));
    await flush();
    expect(domainPosts(t)).toHaveLength(0);
    expect(await t.session.createAnother()).toMatchObject({ kind: 'refused', reason: 'unresolved-candidates' });
  });

  it('Create another with no fence creates exactly one separate operation', async () => {
    const t = setup();
    t.session.associate(OP1);
    const discovery = t.session.discover();
    (await t.win.untilCalls(1)).respond(200, recovered('committed', { result: { state: 'available', result: { widgetId: 7 }, location: '/fixture/widgets/7' } }));
    (await t.win.untilCalls(2)).respond(200, listed([]));
    await discovery;
    const another = t.session.createAnother();
    (await t.win.untilCalls(3)).respond(201, issuedPayload(OP2));
    const post = await t.win.untilCalls(4);
    expect(post.headers['Idempotency-Key']).toBe(`cco1.t${OP2}.mac`);
    post.respond(201, committedPayload(OP2, { widgetId: 8 }));
    expect(await another).toMatchObject({ kind: 'created' });
    expect(issuances(t)).toHaveLength(1);
    expect(domainPosts(t)).toHaveLength(1);
  });

  it('an issued (unbound) associated operation is adopted: Check and Cancel only; the current draft cannot claim it', async () => {
    const t = setup();
    t.session.associate(OP1);
    const discovery = t.session.discover();
    (await t.win.untilCalls(1)).respond(200, recovered('issued', { recoveryTicket: RTICKET }));
    (await t.win.untilCalls(2)).respond(200, listed([unusedRow(OP1)], { accepted: 0, unused: 1 }));
    await discovery;
    expect(t.session.current).toMatchObject({ operationId: OP1, state: S.UNCONFIRMED, bound: false, associated: true });
    expect(t.session.candidates).toEqual([]);
    expect(ids(t.session.view())).toEqual(['check', 'close', 'discard', 'all']);
    expect(await t.session.submit()).toMatchObject({ kind: 'refused', reason: 'unresolved-original' });
    expect(await t.session.retryWithCurrentDraft()).toMatchObject({ kind: 'refused', reason: 'original-unbound' });
    expect(issuances(t)).toHaveLength(0);
    expect(domainPosts(t)).toHaveLength(0);
  });

  it('an accepted associated operation offers verification of re-entered values under the recovery ticket only', async () => {
    const t = setup();
    t.session.associate(OP1);
    const discovery = t.session.discover();
    (await t.win.untilCalls(1)).respond(200, recovered('accepted', { recoveryTicket: RTICKET }));
    (await t.win.untilCalls(2)).respond(200, listed([], { accepted: 1, unused: 0 }));
    await discovery;
    expect(ids(t.session.view())).toContain('retry-current');
    const verify = runCreationAction(t.session, 'retry-current');
    const post = await t.win.untilCalls(3);
    expect(post.headers['Idempotency-Key']).toBe(RTICKET);
    post.respond(201, committedPayload(OP1));
    expect(await verify).toMatchObject({ kind: 'created' });
    expect(issuances(t)).toHaveLength(0);
  });

  for (const [label, answer, state] of [
    ['closed', recovered('closed'), S.CLOSED],
    ['expired', recovered('expired'), S.EXPIRED_UNUSED],
    ['rejected', recovered('rejected', { outcomeCode: 'NOTE_INVALID' }), S.REJECTED],
  ]) {
    it(`a ${label} associated operation allows the ordinary Create (still through the server fence)`, async () => {
      const t = setup();
      t.session.associate(OP1);
      const discovery = t.session.discover();
      (await t.win.untilCalls(1)).respond(200, answer);
      (await t.win.untilCalls(2)).respond(200, listed([]));
      await discovery;
      expect(t.session.current).toMatchObject({ operationId: OP1, state });
      const pressed = t.session.submit();
      (await t.win.untilCalls(3)).respond(201, issuedPayload(OP2));
      (await t.win.untilCalls(4)).respond(201, committedPayload(OP2));
      expect(await pressed).toMatchObject({ kind: 'created' });
    });
  }

  for (const [label, answer, state] of [
    ['deleted result', recovered('committed', { result: { state: 'deleted' } }), S.DELETED_RESULT],
    ['replaced timeline', recovered('replaced-timeline'), S.REPLACED_TIMELINE],
    ['historical commit', recovered('historical', { state: 'committed', result: { state: 'available', result: { widgetId: 7 }, location: '/fixture/widgets/7' } }), S.CREATED],
  ]) {
    it(`a ${label} associated operation needs an explicit choice before anything new`, async () => {
      const t = setup();
      t.session.associate(OP1);
      const discovery = t.session.discover();
      (await t.win.untilCalls(1)).respond(200, answer);
      (await t.win.untilCalls(2)).respond(200, listed([]));
      await discovery;
      expect(t.session.current).toMatchObject({ operationId: OP1, state });
      expect(await t.session.submit()).toMatchObject({ kind: 'refused', reason: 'explicit-create-another-required' });
      expect(ids(t.session.view())).toContain('create-another');
      expect(issuances(t)).toHaveLength(0);
    });
  }

  it('a failed specific read keeps the association and the draft, fences new creation, and a retry recovers it', async () => {
    const t = setup();
    t.session.associate(OP1);
    const discovery = t.session.discover();
    (await t.win.untilCalls(1)).reject();
    expect(await discovery).toMatchObject({ state: D.UNAVAILABLE });
    expect(t.session.association).toBe(OP1);
    expect(t.session.current).toBeNull();
    expect(t.session.view()).toMatchObject({ state: 'discovery-unavailable' });
    expect(await t.session.submit()).toMatchObject({ kind: 'refused', reason: 'discovery-unavailable' });
    expect(await t.session.createAnother()).toMatchObject({ kind: 'refused' });
    expect(t.session.nativeFallbackAllowed()).toBe(false);
    expect(issuances(t)).toHaveLength(0);
    const retry = runCreationAction(t.session, 'discover');
    const read = await t.win.untilCalls(2);
    expect(read.url).toBe('/creation-operations/recover');
    read.respond(200, recovered('committed', { result: { state: 'available', result: { widgetId: 7 }, location: '/fixture/widgets/7' } }));
    (await t.win.untilCalls(3)).respond(200, listed([]));
    await retry;
    expect(t.session.current).toMatchObject({ operationId: OP1, state: S.CREATED, associated: true });
  });

  it('an unreadable specific answer is unavailable too, never "fresh"', async () => {
    const t = setup();
    t.session.associate(OP1);
    const discovery = t.session.discover();
    (await t.win.untilCalls(1)).respondRaw(500);
    expect(await discovery).toMatchObject({ state: D.UNAVAILABLE });
    expect(t.session.association).toBe(OP1);
  });

  it('wrong owner, type or scope (the server\'s not-found) settles the association as a generic unavailable original that still fences new creation (WP04A-F4)', async () => {
    const t = setup();
    t.session.associate(OP1);
    const discovery = t.session.discover();
    (await t.win.untilCalls(1)).respond(404, { status: 'error', code: 'CREATION_OPERATION_NOT_FOUND', creation: { disposition: 'not-found' } });
    (await t.win.untilCalls(2)).respond(200, listed([]));
    expect(await discovery).toMatchObject({ state: D.COMPLETE });
    expect(t.session.association).toBeNull();
    expect(t.session.current).toBeNull();
    expect(t.session.ownership).toEqual({ operationId: OP1, state: 'original-unavailable', held: true });
    expect(await t.session.submit()).toMatchObject({ kind: 'refused', reason: 'explicit-create-another-required' });
    expect(issuances(t)).toHaveLength(0);
  });

  it('an obsolete answer never decides a replacement form\'s ownership', async () => {
    const t = setup();
    t.session.associate(OP1);
    const first = t.session.discover();
    const staleRead = await t.win.untilCalls(1);
    // The form is replaced by one associated with OP2 before OP1's answer.
    t.session.associate(OP2);
    const second = t.session.discover();
    staleRead.respond(200, recovered('committed', { result: { state: 'available', result: { widgetId: 7 }, location: '/fixture/widgets/7' } }));
    const reads = [];
    for (let n = 2; n <= 6; n += 1) {
      const call = await t.win.untilCalls(n);
      reads.push(call.url);
      if (call.url === '/creation-operations/recover') {
        const { operationId } = JSON.parse(call.body);
        call.respond(200, { status: 'ok', creation: { disposition: 'issued', operationId, recoveryTicket: RTICKET } });
      } else {
        call.respond(200, listed([]));
      }
      await flush();
      if (t.session.current) break;
    }
    await Promise.all([first, second]);
    expect(t.session.current).toMatchObject({ operationId: OP2, state: S.UNCONFIRMED, associated: true });
    expect(recovers(t).map((call) => JSON.parse(call.body).operationId)).toContain(OP2);
    expect(t.session.association).toBeNull();
  });

  it('nothing about the association reaches browser storage', async () => {
    const t = setup();
    t.session.associate(OP1);
    const discovery = t.session.discover();
    (await t.win.untilCalls(1)).respond(200, recovered('issued', { recoveryTicket: RTICKET }));
    (await t.win.untilCalls(2)).respond(200, listed([unusedRow(OP1)], { accepted: 0, unused: 1 }));
    await discovery;
    expect(t.memory.getItem(CREATION_STORAGE_KEY) ?? '').not.toContain(RTICKET);
    expect(t.memory.getItem(CREATION_STORAGE_KEY) ?? '').not.toContain('Original A');
  });
});
