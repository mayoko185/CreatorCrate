// ID-F2 — client controller recovery by payload availability (F1) and
// deliberate discovery of several unresolved operations (F4). Deterministic:
// every request is a barrier the test answers explicitly.
import { describe, expect, it } from 'vitest';
import {
  CREATION_MESSAGES as M,
  CREATION_STATES as S,
  CREATION_STORAGE_KEY,
  createCreationOperationRegistry,
  runCreationAction,
} from '../src/static/client/creation-operation.js';
import {
  committedPayload, createFakeWindow, createHost, dispositionPayload, flush, issuedPayload, MemoryStorage,
} from './helpers/creation-client-harness.js';

const TYPE = 'fixture.widget.create';
const SCOPE = 'fixture-shelf:1';
const OP1 = 'a'.repeat(32);
const OP2 = 'b'.repeat(32);
const OP3 = 'c'.repeat(32);
const OP4 = 'd'.repeat(32);
const RTICKET = 'ccr1.recovered.mac';
const ORIGINAL = [['title', 'Original A'], ['parts', 'part A'], ['parts', '']];
const CHANGED = [['title', 'Changed B'], ['parts', 'part B'], ['parts', '']];

function setup({ stored = [], key = 'dialog:widget', dirty = true, ...options } = {}) {
  const memory = new MemoryStorage();
  if (stored.length > 0) memory.setItem(CREATION_STORAGE_KEY, JSON.stringify({ v: 1, ops: stored }));
  const win = createFakeWindow({ storage: options.storage ?? memory });
  const registry = createCreationOperationRegistry(win, { now: () => 1_800_000_000_000 });
  const host = createHost({ entries: CHANGED });
  host.dirty = dirty;
  host.adapter.draftDirty = () => host.dirty;
  host.allowCreateAnother = true;
  const session = registry.session(key, { operationType: TYPE, scope: SCOPE });
  session.attach(host.adapter);
  return { win, registry, host, session };
}

const listed = (operations, extra = {}) => ({ status: 'ok', creation: { disposition: 'listed', operations, nextCursor: null, ...extra } });
const recovered = (disposition, operationId = OP1, extra = {}) => ({
  status: 'ok',
  creation: {
    disposition, operationId, ...(disposition === 'issued' || disposition === 'accepted'
      ? { recoveryTicket: RTICKET, bound: disposition === 'accepted' } : {}),
    ...extra,
  },
});
const ids = (view) => view.actions.map((a) => a.id);
const stored = (id = OP1, k = 'dialog:widget') => ({ id, t: TYPE, s: SCOPE, d: 1_800_000_000_000, st: 'dispatched', k });

// Discovery after a reload with this browser's metadata: one stored operation.
async function adoptStored(t, disposition) {
  const discovery = t.session.discover();
  (await t.win.untilCalls(1)).respond(200, listed([]));
  (await t.win.untilCalls(2)).respond(200, recovered(disposition));
  await discovery;
  return t.session.current;
}

describe('F1 case C — original values lost, nothing bound yet', () => {
  it('never lets the current draft claim the operation: no re-entry action, refused locally, Create refused', async () => {
    const t = setup({ stored: [stored()] });
    const op = await adoptStored(t, 'issued');
    expect(op).toMatchObject({ operationId: OP1, ticket: RTICKET, intent: null, bound: false, state: S.UNCONFIRMED });
    const view = t.session.view();
    expect(view.messages).toEqual([M.unconfirmed, M.intentUnavailable, M.unboundOptions]);
    expect(view.messages.join(' ')).not.toContain('retry it');
    expect(ids(view)).toEqual(['check', 'close', 'discard', 'all']);
    const calls = t.win.calls.length;
    expect(await t.session.retryWithCurrentDraft()).toMatchObject({ kind: 'refused', reason: 'original-unbound' });
    expect(await runCreationAction(t.session, 'retry-current')).toMatchObject({ kind: 'refused', reason: 'original-unbound' });
    expect(await t.session.submit()).toMatchObject({ kind: 'refused', reason: 'unresolved-original' });
    expect(await t.session.retryOriginal()).toMatchObject({ kind: 'refused', reason: 'intent-unavailable' });
    expect(t.win.calls).toHaveLength(calls);
  });

  it('a stale "issued" status keeps it unverifiable; once the server reports a bound fingerprint, verification is offered', async () => {
    const t = setup({ stored: [stored()] });
    await adoptStored(t, 'issued');
    const check = t.session.checkResult();
    const status = await t.win.untilCalls(3);
    expect(status).toMatchObject({ url: '/creation-operations/status', method: 'GET' });
    expect(status.headers['Idempotency-Key']).toBe(RTICKET);
    status.respond(200, recovered('issued'));
    await check;
    expect(ids(t.session.view())).not.toContain('retry-current');
    const again = t.session.checkResult();
    (await t.win.untilCalls(4)).respond(200, { status: 'ok', creation: { disposition: 'accepted', operationId: OP1 } });
    await again;
    expect(t.session.current.bound).toBe(true);
    const view = t.session.view();
    expect(view.messages).toEqual([M.unconfirmed, M.intentUnavailable, M.verifyReentered]);
    expect(view.actions.find((a) => a.id === 'retry-current').label).toBe('Verify re-entered values');
    // Bound is monotonic: a later stale "issued" answer cannot withdraw it.
    const stale = t.session.checkResult();
    (await t.win.untilCalls(5)).respond(200, recovered('issued'));
    await stale;
    expect(t.session.current.bound).toBe(true);
  });

  it('K: Close wins → the current draft becomes an intentional new creation under a fresh key', async () => {
    const t = setup({ stored: [stored()] });
    await adoptStored(t, 'issued');
    const closing = t.session.closeOriginal();
    const close = await t.win.untilCalls(3);
    expect(close).toMatchObject({ url: '/creation-operations/close', method: 'POST' });
    expect(close.headers['Idempotency-Key']).toBe(RTICKET);
    close.respond(200, { status: 'ok', creation: { disposition: 'closed', operationId: OP1 } });
    await closing;
    expect(t.session.current.state).toBe(S.CLOSED);
    expect(t.session.view().messages).toEqual([M.closed]);
    const created = t.session.submit();
    const issue = await t.win.untilCalls(4);
    expect(issue).toMatchObject({ url: '/creation-operations', method: 'POST' });
    issue.respond(201, issuedPayload(OP2));
    const delivery = await t.win.untilCalls(5);
    expect(delivery.headers['Idempotency-Key']).toBe(`cco1.t${OP2}.mac`);
    expect([...delivery.body.entries()]).toEqual(CHANGED);
    delivery.respond(201, committedPayload(OP2));
    expect(await created).toMatchObject({ kind: 'created' });
  });

  it('L: the original commits before Close → its result is recovered and the unsaved edits are kept', async () => {
    const t = setup({ stored: [stored()] });
    await adoptStored(t, 'issued');
    const closing = t.session.closeOriginal();
    (await t.win.untilCalls(3)).respond(200, committedPayload(OP1, { replayed: true }));
    await closing;
    expect(t.session.current.state).toBe(S.CREATED);
    expect(t.host.created).toHaveLength(0); // the host's success path (form reset) did not run
    expect(t.session.retainsDraft()).toBe(true);
    const view = t.session.view();
    expect(view.messages).toEqual([M.createdChanged]);
    expect(ids(view)).toEqual(['view', 'discard', 'create-another', 'acknowledge', 'all']);
  });

  it('L: with an untouched form the recovered creation completes normally', async () => {
    const t = setup({ stored: [stored()], dirty: false });
    await adoptStored(t, 'issued');
    const closing = t.session.closeOriginal();
    (await t.win.untilCalls(3)).respond(200, committedPayload(OP1, { replayed: true }));
    await closing;
    expect(t.host.created).toHaveLength(1);
    expect(t.session.current).toBeNull();
  });

  it('M: a lost or uncertain Close keeps the original unresolved and mints nothing', async () => {
    const t = setup({ stored: [stored()] });
    await adoptStored(t, 'issued');
    const lost = t.session.closeOriginal();
    (await t.win.untilCalls(3)).reject();
    await lost;
    expect(t.session.current).toMatchObject({ operationId: OP1, state: S.UNCONFIRMED });
    expect(t.session.view().messages).toContain(M.requestFailed);
    const unknown = t.session.closeOriginal();
    (await t.win.untilCalls(4)).respond(500, dispositionPayload('outcome-unknown'));
    await unknown;
    expect(t.session.current).toMatchObject({ operationId: OP1, state: S.UNCONFIRMED });
    expect(ids(t.session.view())).toEqual(['check', 'close', 'discard', 'all']);
    expect(t.win.calls.filter((c) => c.url === '/creation-operations' && c.method === 'POST')).toHaveLength(0);
  });

  it('storage unavailable: the same rules apply to an operation found through the listing', async () => {
    const t = setup({ storage: 'throws' });
    const discovery = t.session.discover();
    (await t.win.untilCalls(1)).respond(200, listed([{ operationId: OP1, category: 'submitted-unresolved', rank: 0, issuedAt: 1 }], { counts: { accepted: 1, unused: 0 } }));
    (await t.win.untilCalls(2)).respond(200, recovered('accepted'));
    await discovery;
    expect(t.session.current).toMatchObject({ operationId: OP1, bound: true, intent: null });
    expect(ids(t.session.view())).toEqual(['check', 'retry-current', 'close', 'discard', 'all']);
  });
});

describe('F1 case B — original values lost, fingerprint bound', () => {
  it('J: different re-entered values are refused; they never become the original and no key is minted', async () => {
    const t = setup({ stored: [stored()] });
    await adoptStored(t, 'accepted');
    const verifying = t.session.retryWithCurrentDraft();
    const delivery = await t.win.untilCalls(3);
    expect(delivery.headers['Idempotency-Key']).toBe(RTICKET);
    expect([...delivery.body.entries()]).toEqual(CHANGED);
    delivery.respond(409, dispositionPayload('payload-mismatch', { operationId: OP1 }));
    await verifying;
    expect(t.session.current).toMatchObject({ operationId: OP1, state: S.PAYLOAD_MISMATCH, intent: null, verificationMismatch: true });
    const view = t.session.view();
    expect(view.messages[0]).toBe(M.verificationMismatch);
    expect(view.messages).not.toContain(M.payloadMismatch);
    expect(ids(view)).toEqual(['check', 'retry-current', 'close', 'discard', 'all']);
    expect(t.win.calls.filter((c) => c.url === '/creation-operations' && c.method === 'POST')).toHaveLength(0);
  });

  it('I: identical re-entered values complete the original; they are adopted as its intent only on a match', async () => {
    const t = setup({ stored: [stored()] });
    await adoptStored(t, 'accepted');
    t.host.draft = ORIGINAL.map(([n, v]) => [n, v]);
    const verifying = t.session.retryWithCurrentDraft();
    const delivery = await t.win.untilCalls(3);
    expect([...delivery.body.entries()]).toEqual(ORIGINAL);
    delivery.respond(201, committedPayload(OP1));
    expect(await verifying).toMatchObject({ kind: 'created' });
    expect(t.host.created).toHaveLength(1);
    expect(t.session.current).toBeNull();
  });

  it('a lost verification answer leaves the operation unresolved and records nothing as the original', async () => {
    const t = setup({ stored: [stored()] });
    const op = await adoptStored(t, 'accepted');
    const verifying = t.session.retryWithCurrentDraft();
    (await t.win.untilCalls(3)).reject();
    await verifying;
    expect(op).toMatchObject({ state: S.UNCONFIRMED, intent: null });
    // A server refusal of an unbound operation is reported as such.
    const again = t.session.retryWithCurrentDraft();
    (await t.win.untilCalls(4)).respond(409, dispositionPayload('unverified', { operationId: OP1, bound: false }));
    await again;
    expect(op.intent).toBeNull();
    expect(t.session.view().messages).toContain(M.unverified);
  });
});

describe('F1 case A — original intent retained in this page', () => {
  it('N/O: retry sends the exact original under the original key even while unbound; the changed draft stays separate', async () => {
    const t = setup();
    t.host.draft = ORIGINAL.map(([n, v]) => [n, v]);
    const pending = t.session.submit();
    (await t.win.untilCalls(1)).respond(201, issuedPayload(OP1));
    (await t.win.untilCalls(2)).reject();
    await pending;
    const check = t.session.checkResult();
    (await t.win.untilCalls(3)).respond(200, { status: 'ok', creation: { disposition: 'issued', operationId: OP1 } });
    await check;
    expect(t.session.current).toMatchObject({ bound: false, state: S.UNCONFIRMED });
    t.host.draft = CHANGED.map(([n, v]) => [n, v]);
    const view = t.session.view();
    expect(view.messages).toContain(M.changedDraft);
    expect(ids(view)).toEqual(['check', 'retry', 'close', 'discard']);
    const retry = t.session.retryOriginal();
    const delivery = await t.win.untilCalls(4);
    expect(delivery.headers['Idempotency-Key']).toBe(`cco1.t${OP1}.mac`);
    expect([...delivery.body.entries()]).toEqual(ORIGINAL);
    delivery.respond(201, committedPayload(OP1));
    await retry;
    expect(t.session.current.state).toBe(S.CREATED);
    expect(t.session.view().messages).toEqual([M.createdChanged]);
  });
});

describe('F4 — deliberate selection among several unresolved operations', () => {
  it('several listed unresolved operations are offered, never silently attached; selecting one adopts only it', async () => {
    const t = setup({ storage: 'missing' });
    const discovery = t.session.discover();
    const listing = await t.win.untilCalls(1);
    expect(listing.url).toBe(`/creation-operations?operationType=${encodeURIComponent(TYPE)}&scope=${encodeURIComponent(SCOPE)}&limit=20`);
    listing.respond(200, listed([
      { operationId: OP1, category: 'submitted-unresolved', rank: 0, issuedAt: 1_800_000_000_000 },
      { operationId: OP2, category: 'submitted-unresolved', rank: 0, issuedAt: 1_799_000_000_000 },
      { operationId: OP3, category: 'unused', rank: 1, issuedAt: 1_798_000_000_000 },
      { operationId: OP4, category: 'committed', rank: 2, issuedAt: 1_797_000_000_000 },
    ], { counts: { accepted: 2, unused: 1 } }));
    const result = await discovery;
    expect(t.win.calls).toHaveLength(1); // no recover until a deliberate choice
    expect(t.session.current).toBeNull();
    expect(result.candidates.map((c) => c.operationId)).toEqual([OP1, OP2, OP3]);
    const view = t.session.view();
    expect(view).toMatchObject({ visible: true, state: 'candidates', messages: [M.candidatesMany] });
    expect(view.candidates.map((c) => c.id)).toEqual([OP1, OP2, OP3]);
    expect(view.candidates[2].label).toMatch(/not received yet$/);
    expect(ids(view)).toEqual(['all']);
    expect(t.session.retainsDraft()).toBe(false);
    const selecting = runCreationAction(t.session, `select:${OP2}`);
    const recover = await t.win.untilCalls(2);
    expect(JSON.parse(recover.body)).toEqual({ operationType: TYPE, scope: SCOPE, operationId: OP2 });
    recover.respond(200, recovered('accepted', OP2));
    expect(await selecting).toMatchObject({ kind: 'selected' });
    expect(t.session.current.operationId).toBe(OP2);
    const after = t.session.view();
    expect(after.messages).toContain(M.candidatesOther);
    expect(after.candidates).toEqual([]);
    // While one is unresolved, another cannot be selected over it.
    expect(await t.session.select(OP1)).toMatchObject({ kind: 'refused', reason: 'unresolved-current' });
  });

  it('an unused ticket found only by the listing is offered but not adopted, and does not hide a lone admitted one', async () => {
    const alone = setup({ storage: 'missing' });
    const d1 = alone.session.discover();
    (await alone.win.untilCalls(1)).respond(200, listed([{ operationId: OP3, category: 'unused', rank: 1, issuedAt: 1 }], { counts: { accepted: 0, unused: 1 } }));
    await d1;
    expect(alone.session.current).toBeNull();
    expect(alone.session.view()).toMatchObject({ state: 'candidates', messages: [M.candidatesOne] });

    const mixed = setup({ storage: 'missing' });
    const d2 = mixed.session.discover();
    (await mixed.win.untilCalls(1)).respond(200, listed([
      { operationId: OP1, category: 'submitted-unresolved', rank: 0, issuedAt: 2 },
      { operationId: OP3, category: 'unused', rank: 1, issuedAt: 1 },
    ], { counts: { accepted: 1, unused: 1 } }));
    (await mixed.win.untilCalls(2)).respond(200, recovered('accepted', OP1));
    await d2;
    expect(mixed.session.current.operationId).toBe(OP1);
    expect(mixed.session.candidates.map((c) => c.operationId)).toEqual([OP3]);
  });

  it('this session\'s own stored operation is adopted; others stay distinct candidates', async () => {
    const t = setup({ stored: [stored(OP1), stored(OP2, 'dialog:other')] });
    const discovery = t.session.discover();
    (await t.win.untilCalls(1)).respond(200, listed([{ operationId: OP3, category: 'submitted-unresolved', rank: 0, issuedAt: 3 }], { counts: { accepted: 1, unused: 0 } }));
    (await t.win.untilCalls(2)).respond(200, recovered('issued', OP1));
    await discovery;
    // OP2 belongs to another session key: not even recovered here.
    expect(t.win.calls.map((c) => c.url)).toEqual([expect.stringContaining('/creation-operations?'), '/creation-operations/recover']);
    expect(t.session.current.operationId).toBe(OP1);
    expect(t.session.candidates.map((c) => c.operationId)).toEqual([OP3]);
  });

  it('beyond the first page: counts reveal hidden operations and Show more pages the listing with its cursor', async () => {
    const t = setup({ storage: 'missing' });
    const discovery = t.session.discover();
    const page1 = Array.from({ length: 20 }, (_, n) => ({ operationId: n.toString(16).padStart(32, '0'), category: 'submitted-unresolved', rank: 0, issuedAt: 100 - n }));
    (await t.win.untilCalls(1)).respond(200, listed(page1, { nextCursor: 'c1.next', counts: { accepted: 22, unused: 0 } }));
    await discovery;
    expect(t.session.current).toBeNull();
    let view = t.session.view();
    expect(view.candidates).toHaveLength(5);
    expect(ids(view)).toEqual(['more', 'all']);
    for (let n = 0; n < 3; n += 1) await runCreationAction(t.session, 'more');
    expect(t.win.calls).toHaveLength(1); // still within the loaded page
    expect(t.session.view().candidates).toHaveLength(20);
    const more = runCreationAction(t.session, 'more');
    const page2 = await t.win.untilCalls(2);
    expect(new URL(page2.url, 'http://x').searchParams.get('cursor')).toBe('c1.next');
    page2.respond(200, listed([
      { operationId: 'e'.repeat(32), category: 'submitted-unresolved', rank: 0, issuedAt: 2 },
      { operationId: 'f'.repeat(32), category: 'submitted-unresolved', rank: 0, issuedAt: 1 },
      { operationId: '1'.repeat(32), category: 'committed', rank: 2, issuedAt: 0 },
    ], { nextCursor: 'c1.history', counts: { accepted: 22, unused: 0 } }));
    await more;
    await flush();
    view = t.session.view();
    expect(view.candidates).toHaveLength(22);
    // Only history remains: no further page is requested.
    expect(ids(view)).toEqual(['all']);
  });
});
