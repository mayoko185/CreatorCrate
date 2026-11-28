// ID-Notes-F1 (N-F2) — recovery discovery is an explicit state of the shared
// creation session, never an empty answer. A host that requires discovery
// (app-dialogs.js data-creation-discover) starts no new operation and allows
// no unkeyed native fallback until discovery completed and found nothing
// unresolved. Deterministic: every request is a barrier the test answers.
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
const RTICKET = 'ccr1.recovered.mac';

function setup({ stored = [], requiresDiscovery = true, storage = null, fetch = true } = {}) {
  const memory = storage ?? new MemoryStorage();
  if (stored.length > 0) memory.setItem(CREATION_STORAGE_KEY, JSON.stringify({ v: 1, ops: stored }));
  const win = createFakeWindow({ storage: memory, fetch });
  const registry = createCreationOperationRegistry(win, { now: () => 1_800_000_000_000 });
  const host = createHost({ entries: [['title', 'Newer'], ['parts', 'n']] });
  host.adapter.requiresDiscovery = requiresDiscovery;
  host.adapter.draftDirty = () => true;
  const session = registry.session('dialog:widget', { operationType: TYPE, scope: SCOPE });
  session.attach(host.adapter);
  return { win, registry, host, session, memory };
}

const listed = (operations, extra = {}) => ({ status: 'ok', creation: { disposition: 'listed', operations, nextCursor: null, ...extra } });
const stored = (id = OP1) => ({ id, t: TYPE, s: SCOPE, d: 1_800_000_000_000, st: 'dispatched', k: 'dialog:widget' });
const issuances = (t) => t.win.calls.filter((call) => call.url === '/creation-operations' && call.method === 'POST');
const ids = (view) => view.actions.map((a) => a.id);

describe('N-F2 — discovery states', () => {
  it('starts not performed; a clean listing completes it and allows a keyed creation and the native fallback', async () => {
    const t = setup();
    expect(t.session.discoveryState()).toBe(D.NOT_PERFORMED);
    expect(t.session.nativeFallbackAllowed()).toBe(false);
    const discovery = t.session.discover();
    expect(t.session.discoveryState()).toBe(D.PENDING);
    (await t.win.untilCalls(1)).respond(200, listed([], { counts: { accepted: 0, unused: 0 } }));
    expect(await discovery).toMatchObject({ state: D.COMPLETE });
    expect(t.session.discoveryState()).toBe(D.COMPLETE);
    expect(t.session.nativeFallbackAllowed()).toBe(true);
    expect(t.session.view().visible).toBe(false);
    const created = t.session.submit();
    (await t.win.untilCalls(2)).respond(201, issuedPayload(OP1));
    (await t.win.untilCalls(3)).respond(201, committedPayload(OP1));
    expect(await created).toMatchObject({ kind: 'created' });
    expect(issuances(t)).toHaveLength(1);
  });

  for (const [label, answer] of [
    ['a failed request', (call) => call.reject()],
    ['a raw 500', (call) => call.respondRaw(500)],
    ['a refused listing', (call) => call.respond(400, { status: 'error', creation: { disposition: 'invalid-scope' } })],
    ['a malformed listing', (call) => call.respond(200, { status: 'ok', creation: { disposition: 'listed' } })],
    ['an unrelated 200', (call) => call.respond(200, { status: 'ok' })],
  ]) {
    it(`${label} is unavailable, never "no earlier submission": nothing new is sent and the native fallback is refused`, async () => {
      const t = setup();
      const discovery = t.session.discover();
      answer(await t.win.untilCalls(1));
      expect(await discovery).toMatchObject({ state: D.UNAVAILABLE, found: [] });
      expect(t.session.discoveryState()).toBe(D.UNAVAILABLE);
      expect(t.session.current).toBeNull();
      expect(t.session.nativeFallbackAllowed()).toBe(false);
      const view = t.session.view();
      expect(view).toMatchObject({ visible: true, state: 'discovery-unavailable', hint: false, messages: [M.discoveryUnavailable] });
      expect(ids(view)).toEqual(['discover', 'all']);
      expect(await t.session.submit()).toMatchObject({ kind: 'refused', reason: 'discovery-unavailable' });
      expect(await t.session.createAnother()).toMatchObject({ kind: 'refused' });
      expect(t.win.calls).toHaveLength(1);
      expect(issuances(t)).toHaveLength(0);
    });
  }

  it('missing transport is unavailable too', async () => {
    const t = setup({ fetch: false });
    expect(await t.session.discover()).toMatchObject({ state: D.UNAVAILABLE });
    expect(t.session.nativeFallbackAllowed()).toBe(false);
  });

  it('a stored operation whose recover read fails makes the attempt unavailable; it is kept, never treated as gone, and a retry adopts it', async () => {
    const t = setup({ stored: [stored()] });
    const discovery = t.session.discover();
    (await t.win.untilCalls(1)).respond(200, listed([]));
    (await t.win.untilCalls(2)).reject();
    expect(await discovery).toMatchObject({ state: D.UNAVAILABLE });
    expect(t.session.current).toBeNull();
    expect(JSON.parse(t.memory.getItem(CREATION_STORAGE_KEY)).ops.map((op) => op.id)).toEqual([OP1]);
    expect(await t.session.submit()).toMatchObject({ kind: 'refused', reason: 'discovery-unavailable' });
    const retry = runCreationAction(t.session, 'discover');
    expect(t.session.discoveryState()).toBe(D.PENDING);
    (await t.win.untilCalls(3)).respond(200, listed([]));
    (await t.win.untilCalls(4)).respond(200, { status: 'ok', creation: { disposition: 'issued', operationId: OP1, recoveryTicket: RTICKET, bound: false } });
    await retry;
    expect(t.session.current).toMatchObject({ operationId: OP1, state: S.UNCONFIRMED, bound: false });
    expect(t.session.discoveryState()).toBe(D.UNRESOLVED);
    expect(t.session.nativeFallbackAllowed()).toBe(false);
    expect(ids(t.session.view())).toEqual(['check', 'close', 'discard', 'all']);
    expect(issuances(t)).toHaveLength(0);
  });

  it('an unreadable recover answer is unavailable; only the server\'s not-found drops the stored entry', async () => {
    const t = setup({ stored: [stored()] });
    const first = t.session.discover();
    (await t.win.untilCalls(1)).respond(200, listed([]));
    (await t.win.untilCalls(2)).respond(200, { status: 'ok', creation: { disposition: 'something-else' } });
    expect(await first).toMatchObject({ state: D.UNAVAILABLE });
    expect(JSON.parse(t.memory.getItem(CREATION_STORAGE_KEY)).ops).toHaveLength(1);
    const second = t.session.retryDiscovery();
    (await t.win.untilCalls(3)).respond(200, listed([]));
    (await t.win.untilCalls(4)).respond(404, { status: 'error', code: 'CREATION_OPERATION_NOT_FOUND', creation: { disposition: 'not-found' } });
    expect(await second).toMatchObject({ state: D.COMPLETE });
    expect(t.session.nativeFallbackAllowed()).toBe(true);
  });

  it('a creation pressed while discovery is pending waits for it (nothing sent meanwhile), then proceeds with the intent captured at the press', async () => {
    const t = setup();
    const discovery = t.session.discover();
    const listing = await t.win.untilCalls(1);
    const pressed = t.session.submit();
    // A second press joins the same wait.
    expect(t.session.submit()).toBe(pressed);
    expect(t.session.view()).toMatchObject({ visible: true, state: 'discovery-pending', busy: true, hint: false, messages: [M.discoveryPending] });
    expect(t.session.busy()).toBe(true);
    expect(t.session.nativeFallbackAllowed()).toBe(false);
    t.host.draft = [['title', 'Typed after the press'], ['parts', 'x']];
    await flush();
    expect(t.win.calls).toHaveLength(1);
    listing.respond(200, listed([]));
    await discovery;
    const issue = await t.win.untilCalls(2);
    expect(issue).toMatchObject({ url: '/creation-operations', method: 'POST' });
    issue.respond(201, issuedPayload(OP1));
    const delivery = await t.win.untilCalls(3);
    expect([...delivery.body.entries()]).toEqual([['title', 'Newer'], ['parts', 'n']]);
    delivery.respond(201, committedPayload(OP1));
    expect(await pressed).toMatchObject({ kind: 'created' });
    expect(issuances(t)).toHaveLength(1);
  });

  it('a press waiting on discovery that finds an unresolved original is refused: no second operation is started', async () => {
    const t = setup({ stored: [stored()] });
    const discovery = t.session.discover();
    const listing = await t.win.untilCalls(1);
    const pressed = t.session.submit();
    listing.respond(200, listed([]));
    (await t.win.untilCalls(2)).respond(200, { status: 'ok', creation: { disposition: 'issued', operationId: OP1, recoveryTicket: RTICKET, bound: false } });
    await discovery;
    expect(await pressed).toMatchObject({ kind: 'refused', reason: 'unresolved-original' });
    expect(t.session.current).toMatchObject({ operationId: OP1, state: S.UNCONFIRMED });
    expect(issuances(t)).toHaveLength(0);
  });

  it('a press waiting on discovery that fails is refused and offers the retry', async () => {
    const t = setup();
    const discovery = t.session.discover();
    const listing = await t.win.untilCalls(1);
    const pressed = t.session.submit();
    listing.reject();
    await discovery;
    expect(await pressed).toMatchObject({ kind: 'refused', reason: 'discovery-unavailable' });
    expect(t.session.view()).toMatchObject({ state: 'discovery-unavailable' });
    expect(issuances(t)).toHaveLength(0);
  });

  it('a creation pressed before discovery ever ran starts it and waits for it', async () => {
    const t = setup();
    const pressed = t.session.submit();
    const listing = await t.win.untilCalls(1);
    expect(listing.url).toContain('/creation-operations?');
    expect(t.session.discoveryState()).toBe(D.PENDING);
    listing.respond(200, listed([]));
    (await t.win.untilCalls(2)).respond(201, issuedPayload(OP1));
    (await t.win.untilCalls(3)).respond(201, committedPayload(OP1));
    expect(await pressed).toMatchObject({ kind: 'created' });
    expect(t.session.discoveryState()).toBe(D.COMPLETE);
  });

  it('an unbound original found only by the listing is offered, not adopted: discovery is "unresolved" and the native fallback is refused', async () => {
    const t = setup({ storage: new MemoryStorage() });
    const discovery = t.session.discover();
    (await t.win.untilCalls(1)).respond(200, listed([{ operationId: OP1, category: 'unused', rank: 1, issuedAt: 1 }], { counts: { accepted: 0, unused: 1 } }));
    await discovery;
    expect(t.session.current).toBeNull();
    expect(t.session.discoveryState()).toBe(D.UNRESOLVED);
    expect(t.session.nativeFallbackAllowed()).toBe(false);
    expect(t.session.view()).toMatchObject({ state: 'candidates', messages: [M.candidatesOne] });
  });

  it('operations beyond the page read keep discovery "unresolved" even when the page offers none', async () => {
    const t = setup();
    const discovery = t.session.discover();
    (await t.win.untilCalls(1)).respond(200, listed([], { counts: { accepted: 2, unused: 0 } }));
    await discovery;
    expect(t.session.discoveryState()).toBe(D.UNRESOLVED);
    expect(t.session.nativeFallbackAllowed()).toBe(false);
  });

  it('an admitted original discovered server-side is adopted; after a confirmed Close the native fallback and a new creation are allowed', async () => {
    const t = setup();
    const discovery = t.session.discover();
    (await t.win.untilCalls(1)).respond(200, listed([{ operationId: OP1, category: 'submitted-unresolved', rank: 0, issuedAt: 1 }], { counts: { accepted: 1, unused: 0 } }));
    (await t.win.untilCalls(2)).respond(200, { status: 'ok', creation: { disposition: 'accepted', operationId: OP1, recoveryTicket: RTICKET, bound: true } });
    await discovery;
    expect(t.session.current).toMatchObject({ operationId: OP1, state: S.UNCONFIRMED });
    expect(t.session.nativeFallbackAllowed()).toBe(false);
    const closing = t.session.closeOriginal();
    (await t.win.untilCalls(3)).respond(200, { status: 'ok', creation: { disposition: 'closed', operationId: OP1 } });
    await closing;
    expect(t.session.current.state).toBe(S.CLOSED);
    expect(t.session.discoveryState()).toBe(D.COMPLETE);
    expect(t.session.nativeFallbackAllowed()).toBe(true);
    const created = t.session.submit();
    (await t.win.untilCalls(4)).respond(201, issuedPayload(OP2));
    expect((await t.win.untilCalls(5)).headers['Idempotency-Key']).toBe(`cco1.t${OP2}.mac`);
    (await t.win.untilCalls(5)).respond(201, committedPayload(OP2));
    await created;
  });

  it('a candidate whose recover read fails stays offered; Show more that cannot read its page keeps the cursor', async () => {
    const t = setup({ storage: new MemoryStorage() });
    const page = Array.from({ length: 20 }, (_, n) => ({ operationId: n.toString(16).padStart(32, '0'), category: 'submitted-unresolved', rank: 0, issuedAt: 100 - n }));
    const discovery = t.session.discover();
    (await t.win.untilCalls(1)).respond(200, listed(page, { nextCursor: 'c1.next', counts: { accepted: 21, unused: 0 } }));
    await discovery;
    const selecting = t.session.select(page[0].operationId);
    (await t.win.untilCalls(2)).reject();
    expect(await selecting).toMatchObject({ kind: 'unavailable' });
    expect(t.session.candidates.map((c) => c.operationId)).toContain(page[0].operationId);
    for (let n = 0; n < 3; n += 1) await t.session.showMoreCandidates();
    const more = t.session.showMoreCandidates();
    (await t.win.untilCalls(3)).reject();
    expect(await more).toMatchObject({ kind: 'unavailable' });
    expect(t.session.view().candidates).toHaveLength(20);
    expect(ids(t.session.view())).toContain('more');
    expect(t.session.discoveryState()).toBe(D.UNRESOLVED);
  });

  it('a session whose host does not require discovery (opt-out) creates as before, with no discovery request', async () => {
    const t = setup({ requiresDiscovery: false });
    expect(t.session.nativeFallbackAllowed()).toBe(true);
    const created = t.session.submit();
    expect(await t.win.untilCalls(1)).toMatchObject({ url: '/creation-operations', method: 'POST' });
    (await t.win.untilCalls(1)).respond(201, issuedPayload(OP1));
    (await t.win.untilCalls(2)).respond(201, committedPayload(OP1));
    await created;
    expect(t.win.calls.some((call) => call.url.startsWith('/creation-operations?'))).toBe(false);
    expect(t.session.view().visible).toBe(false);
  });

  it('work on the current operation is never gated: an unresolved original keeps Check result while discovery is unavailable', async () => {
    const t = setup({ requiresDiscovery: false });
    const pending = t.session.submit();
    (await t.win.untilCalls(1)).respond(201, issuedPayload(OP1));
    (await t.win.untilCalls(2)).reject();
    await pending;
    t.host.adapter.requiresDiscovery = true;
    const discovery = t.session.discover();
    (await t.win.untilCalls(3)).reject();
    await discovery;
    expect(t.session.nativeFallbackAllowed()).toBe(false);
    const view = t.session.view();
    expect(view.messages).toContain(M.discoveryUnavailableOther);
    expect(ids(view)).toEqual(expect.arrayContaining(['check', 'retry', 'close', 'discover']));
    const check = t.session.checkResult();
    (await t.win.untilCalls(4)).respond(201, committedPayload(OP1, { replayed: true }));
    await check;
    expect(issuances(t)).toHaveLength(1);
  });
});
