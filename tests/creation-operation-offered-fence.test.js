// ID-Notes-F2 (N-F2) — a completed discovery is not clearance. While it
// offers an earlier unresolved operation (issued or accepted, stored or
// server-only, selected or not, on the page read or beyond it), a host that
// requires discovery starts no NEW operation: ordinary Create (and Create
// another) sends no ticket issuance and no domain POST, the draft stays, and
// the existing recovery actions stay offered. Work on an existing operation
// (Check, exact retry, verification, Close, selection, pagination) is never
// fenced. Deterministic: every request is a barrier the test answers.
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

function setup({ stored = [], requiresDiscovery = true, storage = null } = {}) {
  const memory = storage ?? new MemoryStorage();
  if (stored.length > 0) memory.setItem(CREATION_STORAGE_KEY, JSON.stringify({ v: 1, ops: stored }));
  const win = createFakeWindow({ storage: memory });
  const registry = createCreationOperationRegistry(win, { now: () => 1_800_000_000_000 });
  const host = createHost({ entries: [['title', 'Draft B'], ['parts', 'b']] });
  host.adapter.requiresDiscovery = requiresDiscovery;
  host.adapter.draftDirty = () => true;
  const session = registry.session('dialog:widget', { operationType: TYPE, scope: SCOPE });
  session.attach(host.adapter);
  return { win, registry, host, session, memory };
}

const listed = (operations, extra = {}) => ({ status: 'ok', creation: { disposition: 'listed', operations, nextCursor: null, ...extra } });
const unused = (id, issuedAt = 1) => ({ operationId: id, category: 'unused', rank: 1, issuedAt });
const accepted = (id, issuedAt = 1) => ({ operationId: id, category: 'submitted-unresolved', rank: 0, issuedAt });
const recoveredIssued = (id) => ({ status: 'ok', creation: { disposition: 'issued', operationId: id, recoveryTicket: RTICKET, bound: false } });
const recoveredAccepted = (id) => ({ status: 'ok', creation: { disposition: 'accepted', operationId: id, recoveryTicket: RTICKET, bound: true } });
const closed = (id) => ({ status: 'ok', creation: { disposition: 'closed', operationId: id } });
const stored = (id = OP1) => ({ id, t: TYPE, s: SCOPE, d: 1_800_000_000_000, st: 'dispatched', k: 'dialog:widget' });
const issuances = (t) => t.win.calls.filter((call) => call.url === '/creation-operations' && call.method === 'POST');
const domainPosts = (t) => t.win.calls.filter((call) => call.url === '/fixture/shelves/1/widgets');
const ids = (view) => view.actions.map((a) => a.id);
const draftOf = (t) => t.host.draft.map(([n, v]) => [n, v]);

async function discovered(t, operations, extra = {}, recoverAnswers = []) {
  const discovery = t.session.discover();
  (await t.win.untilCalls(1)).respond(200, listed(operations, extra));
  for (let n = 0; n < recoverAnswers.length; n += 1) (await t.win.untilCalls(2 + n)).respond(200, recoverAnswers[n]);
  return discovery;
}

// Every refused Create: nothing new sent, the draft kept, the fence said.
async function expectFenced(t, { reason = 'unresolved-candidates' } = {}) {
  const before = t.win.calls.length;
  const draft = draftOf(t);
  const outcome = await t.session.submit();
  await flush();
  expect(outcome).toMatchObject({ kind: 'refused', reason });
  expect(t.win.calls).toHaveLength(before);
  expect(draftOf(t)).toEqual(draft);
  expect(t.session.nativeFallbackAllowed()).toBe(false);
  return outcome;
}

describe('N-F2 — offered unresolved operations fence a new creation', () => {
  it('A: an issued candidate found only server-side (metadata cleared) refuses ordinary Create: no issuance, no domain POST, draft kept, recovery offered', async () => {
    const t = setup();
    await discovered(t, [unused(OP1)], { counts: { accepted: 0, unused: 1 } });
    expect(t.session.discoveryState()).toBe(D.UNRESOLVED);
    expect(t.session.current).toBeNull();
    await expectFenced(t);
    // A second press is refused the same way (no replacement ticket ever).
    await expectFenced(t);
    expect(issuances(t)).toHaveLength(0);
    expect(domainPosts(t)).toHaveLength(0);
    const view = t.session.view();
    expect(view).toMatchObject({ visible: true, state: 'candidates' });
    expect(view.messages).toEqual([M.candidatesOne, M.candidatesFenced]);
    expect(view.candidates.map((c) => c.id)).toEqual([OP1]);
    expect(ids(view)).toEqual(['all']);
    // Before any refusal the fence message is not shown.
    const fresh = setup();
    await discovered(fresh, [unused(OP1)], { counts: { accepted: 0, unused: 1 } });
    expect(fresh.session.view().messages).toEqual([M.candidatesOne]);
  });

  it('B: an issued original with metadata retained is adopted; ordinary Create with draft B stays refused as the unresolved original', async () => {
    const t = setup({ stored: [stored(OP1)] });
    await discovered(t, [unused(OP1)], { counts: { accepted: 0, unused: 1 } }, [recoveredIssued(OP1)]);
    expect(t.session.current).toMatchObject({ operationId: OP1, state: S.UNCONFIRMED });
    await expectFenced(t, { reason: 'unresolved-original' });
    expect(issuances(t)).toHaveLength(0);
  });

  it('C: with browser storage unavailable, the server listing alone fences ordinary Create', async () => {
    const t = setup({ storage: 'throws' });
    await discovered(t, [unused(OP1)], { counts: { accepted: 0, unused: 1 } });
    await expectFenced(t);
    expect(issuances(t)).toHaveLength(0);
  });

  it('D/E: offered accepted candidates and several issued ones each fence it', async () => {
    const t = setup();
    await discovered(t, [accepted(OP1), accepted(OP2)], { counts: { accepted: 2, unused: 0 } });
    expect(t.session.current).toBeNull();
    expect(t.session.candidates.map((c) => c.operationId)).toEqual([OP1, OP2]);
    await expectFenced(t);
    const u = setup();
    await discovered(u, [unused(OP1), unused(OP2), unused(OP3)], { counts: { accepted: 0, unused: 3 } });
    await expectFenced(u);
    expect(u.session.view().messages).toEqual([M.candidatesMany, M.candidatesFenced]);
  });

  it('E/K/L: resolving one of several issued candidates does not authorize a new creation while another remains; after both are closed an intentional Create starts a fresh identity', async () => {
    const t = setup();
    await discovered(t, [unused(OP1), unused(OP2)], { counts: { accepted: 0, unused: 2 } });
    await expectFenced(t);
    // Select OP1 (allowed while fenced) and close it authoritatively.
    const select1 = runCreationAction(t.session, `select:${OP1}`);
    (await t.win.untilCalls(2)).respond(200, recoveredIssued(OP1));
    expect(await select1).toMatchObject({ kind: 'selected', state: S.UNCONFIRMED });
    expect(ids(t.session.view())).toEqual(expect.arrayContaining(['check', 'close']));
    const close1 = runCreationAction(t.session, 'close');
    (await t.win.untilCalls(3)).respond(200, closed(OP1));
    await close1;
    expect(t.session.current.state).toBe(S.CLOSED);
    // OP2 still offered: still fenced, and still selectable from this view.
    await expectFenced(t);
    const afterOne = t.session.view();
    expect(afterOne.candidates.map((c) => c.id)).toEqual([OP2]);
    expect(afterOne.messages).toEqual(expect.arrayContaining([M.candidatesOther, M.candidatesFenced]));
    expect(issuances(t)).toHaveLength(0);
    const select2 = runCreationAction(t.session, `select:${OP2}`);
    (await t.win.untilCalls(4)).respond(200, recoveredIssued(OP2));
    await select2;
    const close2 = runCreationAction(t.session, 'close');
    (await t.win.untilCalls(5)).respond(200, closed(OP2));
    await close2;
    expect(t.session.discoveryState()).toBe(D.COMPLETE);
    // Resolution alone sends nothing.
    await flush();
    expect(issuances(t)).toHaveLength(0);
    expect(domainPosts(t)).toHaveLength(0);
    // The user's own Create: a fresh identity, carrying the retained draft.
    const created = t.session.submit();
    (await t.win.untilCalls(6)).respond(201, issuedPayload(OP3));
    const delivery = await t.win.untilCalls(7);
    expect(delivery.headers['Idempotency-Key']).toBe(`cco1.t${OP3}.mac`);
    expect([...delivery.body.entries()]).toEqual([['title', 'Draft B'], ['parts', 'b']]);
    delivery.respond(201, committedPayload(OP3));
    expect(await created).toMatchObject({ kind: 'created' });
    expect(issuances(t)).toHaveLength(1);
  });

  it('F: mixed — the lone admitted original is adopted, the issued one stays offered; closing the admitted one leaves the issued fence', async () => {
    const t = setup();
    await discovered(t, [accepted(OP1), unused(OP2)], { counts: { accepted: 1, unused: 1 } }, [recoveredAccepted(OP1)]);
    expect(t.session.current).toMatchObject({ operationId: OP1, state: S.UNCONFIRMED });
    expect(t.session.candidates.map((c) => c.operationId)).toEqual([OP2]);
    await expectFenced(t, { reason: 'unresolved-original' });
    const closing = t.session.closeOriginal();
    (await t.win.untilCalls(3)).respond(200, closed(OP1));
    await closing;
    await expectFenced(t);
    expect(issuances(t)).toHaveLength(0);
  });

  it('G: unresolved operations beyond the first page (cursor, or counted but unlisted) fence it; Show more reconciles a count with no cursor', async () => {
    const t = setup();
    const page = Array.from({ length: 20 }, (_, n) => unused(n.toString(16).padStart(32, '0'), 100 - n));
    await discovered(t, page, { nextCursor: 'c1.next', counts: { accepted: 0, unused: 21 } });
    await expectFenced(t);
    // Counted, never listed, no cursor: still fenced until re-read.
    const u = setup();
    await discovered(u, [], { counts: { accepted: 0, unused: 1 } });
    expect(u.session.discoveryState()).toBe(D.UNRESOLVED);
    await expectFenced(u);
    const more = u.session.showMoreCandidates();
    const reread = await u.win.untilCalls(2);
    expect(reread.url).not.toContain('cursor=');
    reread.respond(200, listed([], { counts: { accepted: 0, unused: 0 } }));
    await more;
    expect(u.session.discoveryState()).toBe(D.COMPLETE);
    const created = u.session.submit();
    (await u.win.untilCalls(3)).respond(201, issuedPayload(OP1));
    (await u.win.untilCalls(4)).respond(201, committedPayload(OP1));
    expect(await created).toMatchObject({ kind: 'created' });
  });

  it('G: a Show more page that cannot be read keeps the fence', async () => {
    const t = setup();
    await discovered(t, [], { counts: { accepted: 0, unused: 1 } });
    const more = t.session.showMoreCandidates();
    (await t.win.untilCalls(2)).reject();
    expect(await more).toMatchObject({ kind: 'unavailable' });
    await expectFenced(t);
  });

  it('H: a candidate whose recover read fails stays offered and keeps the fence', async () => {
    const t = setup();
    await discovered(t, [unused(OP1)], { counts: { accepted: 0, unused: 1 } });
    const selecting = t.session.select(OP1);
    (await t.win.untilCalls(2)).reject();
    expect(await selecting).toMatchObject({ kind: 'unavailable' });
    await expectFenced(t);
    // Only the server's not-found drops it, and then Create works.
    const again = t.session.select(OP1);
    (await t.win.untilCalls(3)).respond(404, { status: 'error', code: 'CREATION_OPERATION_NOT_FOUND', creation: { disposition: 'not-found' } });
    await again;
    expect(t.session.discoveryState()).toBe(D.COMPLETE);
  });

  it('I: a Create pressed while discovery is pending waits, then is refused when discovery offers a candidate', async () => {
    const t = setup();
    const discovery = t.session.discover();
    const listing = await t.win.untilCalls(1);
    const pressed = t.session.submit();
    listing.respond(200, listed([unused(OP1)], { counts: { accepted: 0, unused: 1 } }));
    await discovery;
    expect(await pressed).toMatchObject({ kind: 'refused', reason: 'unresolved-candidates' });
    expect(t.win.calls).toHaveLength(1);
    expect(t.session.view().messages).toContain(M.candidatesFenced);
  });

  it('J: discovery with no candidates leaves ordinary Create normal', async () => {
    const t = setup();
    await discovered(t, [], { counts: { accepted: 0, unused: 0 } });
    const created = t.session.submit();
    (await t.win.untilCalls(2)).respond(201, issuedPayload(OP1));
    (await t.win.untilCalls(3)).respond(201, committedPayload(OP1));
    expect(await created).toMatchObject({ kind: 'created' });
    expect(t.session.view().messages).not.toContain(M.candidatesFenced);
  });

  it('M: the original committed before Close — selecting it recovers the result and keeps draft B; ordinary Create still mints nothing', async () => {
    const t = setup();
    t.host.adapter.reviewChanges = () => {};
    await discovered(t, [unused(OP1)], { counts: { accepted: 0, unused: 1 } });
    await expectFenced(t);
    const selecting = t.session.select(OP1);
    (await t.win.untilCalls(2)).respond(200, { status: 'ok', creation: { ...committedPayload(OP1).creation, recoveryTicket: RTICKET } });
    await selecting;
    expect(t.session.current.state).toBe(S.CREATED);
    const view = t.session.view();
    expect(view.messages).toContain(M.createdChanged);
    expect(ids(view)).toEqual(expect.arrayContaining(['review', 'discard']));
    expect(draftOf(t)).toEqual([['title', 'Draft B'], ['parts', 'b']]);
    expect(await t.session.submit()).toMatchObject({ kind: 'refused', reason: 'explicit-create-another-required' });
    expect(issuances(t)).toHaveLength(0);
  });

  it('N: a lost Close response keeps the operation unresolved and ordinary Create fenced', async () => {
    const t = setup();
    await discovered(t, [unused(OP1)], { counts: { accepted: 0, unused: 1 } });
    const selecting = t.session.select(OP1);
    (await t.win.untilCalls(2)).respond(200, recoveredIssued(OP1));
    await selecting;
    const closing = t.session.closeOriginal();
    (await t.win.untilCalls(3)).reject();
    await closing;
    expect(t.session.current.state).toBe(S.UNCONFIRMED);
    await expectFenced(t, { reason: 'unresolved-original' });
    expect(ids(t.session.view())).toEqual(expect.arrayContaining(['check', 'close']));
    expect(issuances(t)).toHaveLength(0);
  });

  it('O: an exact retry of the current original is never fenced by offered candidates', async () => {
    const t = setup({ requiresDiscovery: false });
    const first = t.session.submit();
    (await t.win.untilCalls(1)).respond(201, issuedPayload(OP1));
    (await t.win.untilCalls(2)).reject();
    await first;
    t.host.adapter.requiresDiscovery = true;
    const discovery = t.session.discover();
    (await t.win.untilCalls(3)).respond(200, listed([unused(OP2)], { counts: { accepted: 1, unused: 1 } }));
    await discovery;
    expect(t.session.candidates.map((c) => c.operationId)).toEqual([OP2]);
    // The unchanged draft is the original: Create resends it exactly.
    const retried = t.session.submit();
    const delivery = await t.win.untilCalls(4);
    expect(delivery.headers['Idempotency-Key']).toBe(`cco1.t${OP1}.mac`);
    delivery.respond(201, committedPayload(OP1, { replayed: false }));
    expect(await retried).toMatchObject({ kind: 'created' });
    expect(issuances(t)).toHaveLength(1);
  });

  it('P: verification of re-entered values for a bound original is never fenced by another offered candidate', async () => {
    const t = setup({ stored: [stored(OP1)] });
    await discovered(t, [accepted(OP1), unused(OP2)], { counts: { accepted: 1, unused: 1 } }, [recoveredAccepted(OP1)]);
    expect(t.session.current).toMatchObject({ operationId: OP1, bound: true });
    expect(t.session.candidates.map((c) => c.operationId)).toEqual([OP2]);
    const verifying = runCreationAction(t.session, 'retry-current');
    const delivery = await t.win.untilCalls(3);
    expect(delivery.headers['Idempotency-Key']).toBe(RTICKET);
    delivery.respond(201, committedPayload(OP1, { replayed: true }));
    expect(await verifying).toMatchObject({ kind: 'created' });
    // The verified values were the original's: completed as that creation.
    expect(t.host.created).toHaveLength(1);
    expect(issuances(t)).toHaveLength(0);
  });

  it('Q: Create another after a committed result works with nothing else offered, and is fenced while another candidate remains', async () => {
    const t = setup();
    t.host.allowCreateAnother = true;
    await discovered(t, [unused(OP1)], { counts: { accepted: 0, unused: 1 } });
    const selecting = t.session.select(OP1);
    (await t.win.untilCalls(2)).respond(200, { status: 'ok', creation: { ...committedPayload(OP1).creation, recoveryTicket: RTICKET } });
    await selecting;
    expect(ids(t.session.view())).toContain('create-another');
    const another = runCreationAction(t.session, 'create-another');
    (await t.win.untilCalls(3)).respond(201, issuedPayload(OP2));
    (await t.win.untilCalls(4)).respond(201, committedPayload(OP2));
    expect(await another).toMatchObject({ kind: 'created' });

    const u = setup();
    u.host.allowCreateAnother = true;
    await discovered(u, [unused(OP1), unused(OP2)], { counts: { accepted: 0, unused: 2 } });
    const sel = u.session.select(OP1);
    (await u.win.untilCalls(2)).respond(200, { status: 'ok', creation: { ...committedPayload(OP1).creation, recoveryTicket: RTICKET } });
    await sel;
    expect(await u.session.createAnother()).toMatchObject({ kind: 'refused', reason: 'unresolved-candidates' });
    expect(issuances(u)).toHaveLength(0);
    expect(u.session.view().candidates.map((c) => c.id)).toEqual([OP2]);
  });

  it('R: a host that does not opt into discovery keeps the ID-F2 behavior', async () => {
    const t = setup({ requiresDiscovery: false });
    await discovered(t, [unused(OP1)], { counts: { accepted: 0, unused: 1 } });
    const created = t.session.submit();
    (await t.win.untilCalls(2)).respond(201, issuedPayload(OP2));
    (await t.win.untilCalls(3)).respond(201, committedPayload(OP2));
    expect(await created).toMatchObject({ kind: 'created' });
    expect(t.session.view().messages).not.toContain(M.candidatesFenced);
  });
});
