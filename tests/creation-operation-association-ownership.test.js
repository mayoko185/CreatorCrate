// WP04A-F4 — a rendered form's ownership of its own earlier operation is kept
// apart from whichever operation the recovery panel presents. Selecting,
// resolving or dismissing another operation, dismissing the form's own
// notice, or a privacy-preserving not-found never turns the form's draft into
// an ordinary fresh creation; only an explicit Create another that the server
// actually issues does. Deterministic: every request is a barrier the test
// answers.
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
const K1 = 'a'.repeat(32);
const K2 = 'b'.repeat(32);
const K3 = 'c'.repeat(32);
const K4 = 'd'.repeat(32);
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

const listed = (operations, counts = { accepted: 0, unused: operations.length }) => ({ status: 'ok', creation: { disposition: 'listed', operations, nextCursor: null, counts } });
const unusedRow = (id, rank = 1) => ({ operationId: id, category: 'unused', rank, issuedAt: 1_800_000_000_000, state: 'issued', currentTimeline: true });
const refusal = (counts = { accepted: 0, unused: 1 }) => ({
  status: 'error', code: 'CREATION_UNRESOLVED', message: 'An earlier submission here is not resolved yet, so nothing new was started.',
  creation: { disposition: 'unresolved', operationType: TYPE, scope: SCOPE, counts },
});
const committedK1 = { status: 'ok', creation: { disposition: 'committed', operationId: K1, result: { state: 'available', result: { widgetId: 7 }, location: '/fixture/widgets/7' } } };
const deletedK1 = { status: 'ok', creation: { disposition: 'committed', operationId: K1, result: { state: 'deleted' } } };
const notFound = { status: 'error', code: 'CREATION_OPERATION_NOT_FOUND', message: 'Creation operation not found.', creation: { disposition: 'not-found' } };
const issuedRecovery = (id) => ({ status: 'ok', creation: { disposition: 'issued', operationId: id, recoveryTicket: RTICKET } });
const closed = (id) => ({ status: 'ok', creation: { disposition: 'closed', operationId: id } });
const issuances = (t) => t.win.calls.filter((call) => call.url === '/creation-operations' && call.method === 'POST');
const domainPosts = (t) => t.win.calls.filter((call) => call.url === '/fixture/shelves/1/widgets');
const ids = (view) => view.actions.map((a) => a.id);

// K1 (the form's own) committed; the listing offers the unsent K2 (and more).
async function recoverCommittedBeside(t, rows = [unusedRow(K2)], first = committedK1) {
  t.session.associate(K1);
  const discovery = t.session.discover();
  (await t.win.untilCalls(1)).respond(first === notFound ? 404 : 200, first);
  (await t.win.untilCalls(2)).respond(200, listed(rows));
  await discovery;
}

async function selectAndAnswer(t, id, answer, n) {
  const selecting = t.session.select(id);
  (await t.win.untilCalls(n)).respond(200, answer);
  return selecting;
}

async function expectOrdinaryCreateSendsNothing(t) {
  const before = t.win.calls.length;
  expect(await t.session.submit()).toMatchObject({ kind: 'refused', reason: 'explicit-create-another-required' });
  expect(await t.session.submit()).toMatchObject({ kind: 'refused', reason: 'explicit-create-another-required' });
  await flush();
  expect(t.win.calls.length).toBe(before);
  expect(t.session.nativeFallbackAllowed()).toBe(false);
  expect(t.session.retainsDraft()).toBe(true);
}

describe('WP04A-F4 — ownership is independent of the selected candidate (F2a)', () => {
  it('A: committed K1, select and Cancel K2: K1 still holds, ordinary Create sends nothing, the panel returns to K1, Create another stays explicit', async () => {
    const t = setup();
    await recoverCommittedBeside(t);
    expect(t.session.current).toMatchObject({ operationId: K1, state: S.CREATED, associated: true });
    expect(t.session.ownership).toEqual({ operationId: K1, state: S.CREATED, held: true });
    expect(t.session.candidates.map((c) => c.operationId)).toEqual([K2]);

    expect(await selectAndAnswer(t, K2, issuedRecovery(K2), 3)).toMatchObject({ kind: 'selected' });
    expect(t.session.current).toMatchObject({ operationId: K2, state: S.UNCONFIRMED });
    expect(t.session.view().messages).toContain(M.ownerHeld);
    // K2 is unresolved: never claimed by the draft.
    expect(await t.session.submit()).toMatchObject({ kind: 'refused' });

    const cancel = runCreationAction(t.session, 'close');
    const close = await t.win.untilCalls(4);
    expect(close.url).toBe('/creation-operations/close');
    close.respond(200, closed(K2));
    await cancel;
    expect(t.session.current).toMatchObject({ operationId: K2, state: S.CLOSED });
    expect(t.session.ownership).toEqual({ operationId: K1, state: S.CREATED, held: true });
    const view = t.session.view();
    expect(view.messages).toEqual([M.otherClosed, M.ownerHeld]);
    expect(view.messages).not.toContain(M.closed);
    expect(ids(view)).toEqual(['acknowledge', 'create-another', 'all']);

    await expectOrdinaryCreateSendsNothing(t);
    expect(t.host.draft).toEqual([['title', 'Original A'], ['parts', 'a']]);

    // Back: the original result is presented again; still explicit only.
    runCreationAction(t.session, 'acknowledge');
    expect(t.session.current).toMatchObject({ operationId: K1, state: S.CREATED });
    const back = t.session.view();
    expect(back.messages).toEqual([M.createdAssociated]);
    expect(ids(back)).toEqual(['view', 'create-another', 'all']);
    await expectOrdinaryCreateSendsNothing(t);
    // Acknowledge on the form's own original changes nothing.
    t.session.acknowledge();
    expect(t.session.current).toMatchObject({ operationId: K1 });
    expect(issuances(t)).toHaveLength(0);
    expect(domainPosts(t)).toHaveLength(0);
    expect(t.host.created).toHaveLength(0);
  });

  it('B: K2 commits while being resolved: it neither completes nor releases the form, nothing is sent from the draft', async () => {
    const t = setup();
    await recoverCommittedBeside(t);
    await selectAndAnswer(t, K2, { status: 'ok', creation: { disposition: 'accepted', operationId: K2, recoveryTicket: RTICKET } }, 3);
    const check = runCreationAction(t.session, 'check');
    (await t.win.untilCalls(4)).respond(200, { status: 'ok', creation: { disposition: 'committed', operationId: K2, result: { state: 'available', result: { widgetId: 9 }, location: '/fixture/widgets/9' } } });
    await check;
    expect(t.session.current).toMatchObject({ operationId: K2, state: S.CREATED });
    // The host's success path (completion, draft reset) never ran for K2.
    expect(t.host.created).toHaveLength(0);
    expect(t.host.resets).toBe(0);
    const view = t.session.view();
    expect(view.messages).toEqual([M.otherCreated, M.ownerHeld]);
    expect(ids(view)).toEqual(['view', 'acknowledge', 'create-another', 'all']);
    expect(view.actions[0].href).toBe('/fixture/widgets/9');
    await expectOrdinaryCreateSendsNothing(t);
    // Discard draft beside K2 resets the draft only; K1 still holds.
    await t.session.discardDraft();
    expect(t.session.ownership.held).toBe(true);
    expect(t.host.created).toHaveLength(0);
    runCreationAction(t.session, 'acknowledge');
    expect(t.session.current).toMatchObject({ operationId: K1, state: S.CREATED });
    expect(issuances(t)).toHaveLength(0);
  });

  it('C: several offered candidates and pagination: resolving each keeps K1 held', async () => {
    const t = setup();
    const rows = [unusedRow(K2), unusedRow(K3), unusedRow(K4)];
    await recoverCommittedBeside(t, rows);
    expect(t.session.candidates).toHaveLength(3);
    let n = 3;
    for (const id of [K2, K3, K4]) {
      await selectAndAnswer(t, id, issuedRecovery(id), n);
      n += 1;
      const cancel = t.session.closeOriginal();
      (await t.win.untilCalls(n)).respond(200, closed(id));
      n += 1;
      await cancel;
      expect(t.session.ownership).toMatchObject({ operationId: K1, held: true });
      await expectOrdinaryCreateSendsNothing(t);
      if (id !== K4) expect(t.session.view().candidates.length).toBeGreaterThan(0);
    }
    expect(t.session.candidates).toEqual([]);
    expect(t.session.discoveryState()).toBe(D.COMPLETE);
    // Show more (nothing more listed) is presentation only.
    await t.session.showMoreCandidates();
    await expectOrdinaryCreateSendsNothing(t);
    expect(issuances(t)).toHaveLength(0);
  });
});

describe('WP04A-F4 — presentation-only actions never release ownership (F2b)', () => {
  it('D: a deleted result offers no Dismiss; repeated ordinary Create and forced acknowledge send nothing; Create another continues', async () => {
    const t = setup();
    await recoverCommittedBeside(t, [], deletedK1);
    expect(t.session.current).toMatchObject({ operationId: K1, state: S.DELETED_RESULT });
    const view = t.session.view();
    expect(view.messages).toEqual([M.deleted, M.explicitChoice]);
    expect(ids(view)).not.toContain('acknowledge');
    expect(ids(view)).toEqual(['create-another', 'discard', 'all']);
    // Even a programmatic Dismiss does not release the guard.
    runCreationAction(t.session, 'acknowledge');
    expect(t.session.current).toMatchObject({ operationId: K1, state: S.DELETED_RESULT });
    await expectOrdinaryCreateSendsNothing(t);
    await expectOrdinaryCreateSendsNothing(t);
    // Discard draft is not an abandonment of the form's ownership either.
    await t.session.discardDraft();
    await expectOrdinaryCreateSendsNothing(t);
    expect(issuances(t)).toHaveLength(0);

    const another = runCreationAction(t.session, 'create-another');
    (await t.win.untilCalls(3)).respond(201, issuedPayload(K2));
    (await t.win.untilCalls(4)).respond(201, committedPayload(K2, { widgetId: 8 }));
    expect(await another).toMatchObject({ kind: 'created' });
    expect(issuances(t)).toHaveLength(1);
    expect(domainPosts(t)).toHaveLength(1);
    expect(t.session.ownership).toBeNull();
  });
});

describe('WP04A-F4 — an unavailable associated original (F2c)', () => {
  it('E/F: the generic not-found keeps a generic unavailable guard: draft kept, nothing sent, no foreign data, explicit Create another works', async () => {
    const t = setup();
    await recoverCommittedBeside(t, [], notFound);
    expect(t.session.association).toBeNull();
    expect(t.session.current).toBeNull();
    expect(t.session.ownership).toEqual({ operationId: K1, state: 'original-unavailable', held: true });
    const view = t.session.view();
    expect(view).toMatchObject({ visible: true, state: 'original-unavailable' });
    expect(view.messages).toEqual([M.ownerUnavailable]);
    expect(ids(view)).toEqual(['create-another', 'all']);
    expect(JSON.stringify(view)).not.toContain(K1);
    expect(view.location).toBeNull();
    await expectOrdinaryCreateSendsNothing(t);
    expect(t.host.draft).toEqual([['title', 'Original A'], ['parts', 'a']]);

    const another = runCreationAction(t.session, 'create-another');
    (await t.win.untilCalls(3)).respond(201, issuedPayload(K2));
    (await t.win.untilCalls(4)).respond(201, committedPayload(K2));
    expect(await another).toMatchObject({ kind: 'created' });
    expect(issuances(t)).toHaveLength(1);
    expect(domainPosts(t)).toHaveLength(1);
  });

  it('an unavailable original beside an offered candidate: the candidate is reviewable, and resolving it still needs the explicit choice', async () => {
    const t = setup();
    await recoverCommittedBeside(t, [unusedRow(K2)], notFound);
    const view = t.session.view();
    expect(view.state).toBe('original-unavailable');
    expect(view.candidates.map((c) => c.id)).toEqual([K2]);
    await selectAndAnswer(t, K2, issuedRecovery(K2), 3);
    expect(t.session.view().messages).toContain(M.ownerUnavailable);
    const cancel = t.session.closeOriginal();
    (await t.win.untilCalls(4)).respond(200, closed(K2));
    await cancel;
    expect(t.session.view().messages).toEqual([M.otherClosed, M.ownerUnavailable]);
    await expectOrdinaryCreateSendsNothing(t);
    runCreationAction(t.session, 'acknowledge');
    expect(t.session.current).toBeNull();
    expect(t.session.view().state).toBe('original-unavailable');
    await expectOrdinaryCreateSendsNothing(t);
  });
});

describe('WP04A-F4 — failed reads and refused separate creation', () => {
  it('G: a failed specific read keeps the association and fences everything until retried', async () => {
    const t = setup();
    t.session.associate(K1);
    const discovery = t.session.discover();
    (await t.win.untilCalls(1)).reject();
    expect(await discovery).toMatchObject({ state: D.UNAVAILABLE });
    expect(t.session.association).toBe(K1);
    expect(await t.session.submit()).toMatchObject({ kind: 'refused', reason: 'discovery-unavailable' });
    expect(await t.session.createAnother()).toMatchObject({ kind: 'refused' });
    expect(issuances(t)).toHaveLength(0);
  });

  it('H: a failed listing after a successful specific read decides nothing; the retry reads K1 again', async () => {
    const t = setup();
    t.session.associate(K1);
    const discovery = t.session.discover();
    (await t.win.untilCalls(1)).respond(200, committedK1);
    (await t.win.untilCalls(2)).reject();
    expect(await discovery).toMatchObject({ state: D.UNAVAILABLE });
    expect(t.session.association).toBe(K1);
    expect(t.session.ownership).toBeNull();
    expect(await t.session.submit()).toMatchObject({ kind: 'refused', reason: 'discovery-unavailable' });
    const retry = t.session.retryDiscovery();
    (await t.win.untilCalls(3)).respond(200, committedK1);
    (await t.win.untilCalls(4)).respond(200, listed([]));
    await retry;
    expect(t.session.ownership).toEqual({ operationId: K1, state: S.CREATED, held: true });
    await expectOrdinaryCreateSendsNothing(t);
  });

  it('I/J/K: Create another refused by the issuance fence keeps ownership; resolving the blocker does not replay it; ordinary Create stays fenced; a new explicit choice creates exactly one', async () => {
    const t = setup();
    await recoverCommittedBeside(t, []);
    // I: refused by the server (K2 prepared elsewhere since).
    const refused = runCreationAction(t.session, 'create-another');
    (await t.win.untilCalls(3)).respond(409, refusal());
    expect(await refused).toMatchObject({ kind: 'undispatched', reason: 'issuance-unresolved' });
    expect(t.host.undispatched).toEqual(['issuanceUnresolved']);
    expect(t.session.current).toMatchObject({ operationId: K1, state: S.CREATED });
    expect(t.session.ownership.held).toBe(true);
    (await t.win.untilCalls(4)).respond(200, listed([unusedRow(K2)]));
    await flush();
    expect(t.session.candidates.map((c) => c.operationId)).toEqual([K2]);
    expect(await t.session.createAnother()).toMatchObject({ kind: 'refused', reason: 'unresolved-candidates' });
    await expectOrdinaryCreateSendsNothing(t);
    // J: resolve the blocker.
    await selectAndAnswer(t, K2, issuedRecovery(K2), 5);
    const cancel = t.session.closeOriginal();
    (await t.win.untilCalls(6)).respond(200, closed(K2));
    await cancel;
    await flush();
    expect(t.win.calls).toHaveLength(6); // nothing replayed by itself
    await expectOrdinaryCreateSendsNothing(t);
    // K: the deliberate choice, again.
    const another = runCreationAction(t.session, 'create-another');
    (await t.win.untilCalls(7)).respond(201, issuedPayload(K3));
    (await t.win.untilCalls(8)).respond(201, committedPayload(K3, { widgetId: 11 }));
    expect(await another).toMatchObject({ kind: 'created' });
    expect(issuances(t)).toHaveLength(2);
    expect(domainPosts(t)).toHaveLength(1);
    expect(t.session.ownership).toBeNull();
  });

  it('a plain issuance failure on Create another keeps the original presented and held', async () => {
    const t = setup();
    await recoverCommittedBeside(t, []);
    const another = t.session.createAnother();
    (await t.win.untilCalls(3)).respond(500, { status: 'error' });
    expect(await another).toMatchObject({ kind: 'undispatched' });
    expect(t.session.current).toMatchObject({ operationId: K1, state: S.CREATED });
    await expectOrdinaryCreateSendsNothing(t);
  });
});

describe('WP04A-F4 — rebinding, obsolete answers, repeats, release', () => {
  it('L: the same form bound again keeps its ownership; no re-read', async () => {
    const t = setup();
    await recoverCommittedBeside(t, []);
    const calls = t.win.calls.length;
    t.session.associate(K1);
    t.session.attach(t.host.adapter);
    await flush();
    expect(t.session.ownership).toEqual({ operationId: K1, state: S.CREATED, held: true });
    expect(t.win.calls.length).toBe(calls);
    await expectOrdinaryCreateSendsNothing(t);
  });

  it('M: an obsolete answer for a replaced form neither installs nor erases ownership', async () => {
    const t = setup();
    t.session.associate(K1);
    const first = t.session.discover();
    const staleRead = await t.win.untilCalls(1);
    t.session.associate(K2);
    const second = t.session.discover();
    staleRead.respond(404, notFound);
    for (let n = 2; n <= 6; n += 1) {
      const call = await t.win.untilCalls(n);
      if (call.url === '/creation-operations/recover') call.respond(200, { status: 'ok', creation: { disposition: 'committed', operationId: K2, result: { state: 'available', result: { widgetId: 9 }, location: '/fixture/widgets/9' } } });
      else call.respond(200, listed([]));
      await flush();
      if (t.session.ownership) break;
    }
    await Promise.all([first, second]);
    expect(t.session.ownership).toEqual({ operationId: K2, state: S.CREATED, held: true });
    expect(t.session.current).toMatchObject({ operationId: K2 });
  });

  it('a different (replacement) form takes the earlier ownership with it', async () => {
    const t = setup();
    await recoverCommittedBeside(t, [], notFound);
    t.session.associate(null);
    expect(t.session.ownership).toBeNull();
  });

  it('N: repeated recovery actions while a selected Cancel is pending share one request', async () => {
    const t = setup();
    await recoverCommittedBeside(t);
    await selectAndAnswer(t, K2, issuedRecovery(K2), 3);
    const a = runCreationAction(t.session, 'close');
    const b = runCreationAction(t.session, 'close');
    expect(await b).toMatchObject({ kind: 'refused' });
    (await t.win.untilCalls(4)).respond(200, closed(K2));
    await a;
    await flush();
    expect(t.win.calls.filter((c) => c.url === '/creation-operations/close')).toHaveLength(1);
    await expectOrdinaryCreateSendsNothing(t);
  });

  it('O: Review changes stays available for the form\'s own created original with newer edits', async () => {
    const t = setup({ dirty: true });
    const reviewed = [];
    t.host.adapter.reviewChanges = (context) => reviewed.push(context.op.operationId);
    await recoverCommittedBeside(t, []);
    expect(ids(t.session.view())).toEqual(['view', 'review', 'discard', 'create-another', 'all']);
    runCreationAction(t.session, 'review');
    expect(reviewed).toEqual([K1]);
    // Discard newer changes completes the form's own original (abandonment).
    await t.session.discardDraft();
    expect(t.host.created).toHaveLength(1);
    expect(t.session.ownership.held).toBe(false);
  });

  for (const [label, answer, state] of [
    ['closed', { status: 'ok', creation: { disposition: 'closed', operationId: K1 } }, S.CLOSED],
    ['rejected', { status: 'ok', creation: { disposition: 'rejected', operationId: K1, outcomeCode: 'NOTE_INVALID' } }, S.REJECTED],
    ['expired', { status: 'ok', creation: { disposition: 'expired', operationId: K1 } }, S.EXPIRED_UNUSED],
  ]) {
    it(`P: a ${label} associated original releases the form: ordinary Create continues through the server fence`, async () => {
      const t = setup();
      await recoverCommittedBeside(t, [], answer);
      expect(t.session.ownership).toEqual({ operationId: K1, state, held: false });
      const pressed = t.session.submit();
      (await t.win.untilCalls(3)).respond(201, issuedPayload(K2));
      (await t.win.untilCalls(4)).respond(201, committedPayload(K2));
      expect(await pressed).toMatchObject({ kind: 'created' });
    });
  }

  it('P: a confirmed Cancel of the associated issued original releases it', async () => {
    const t = setup();
    await recoverCommittedBeside(t, [unusedRow(K1)], issuedRecovery(K1));
    expect(t.session.ownership.held).toBe(true);
    const cancel = t.session.closeOriginal();
    (await t.win.untilCalls(3)).respond(200, closed(K1));
    await cancel;
    expect(t.session.ownership).toEqual({ operationId: K1, state: S.CLOSED, held: false });
    const pressed = t.session.submit();
    (await t.win.untilCalls(4)).respond(201, issuedPayload(K2));
    (await t.win.untilCalls(5)).respond(201, committedPayload(K2));
    expect(await pressed).toMatchObject({ kind: 'created' });
  });

  it('Q: a clean visit with no association creates normally, without extra prompts', async () => {
    const t = setup();
    t.session.associate(null);
    const discovery = t.session.discover();
    (await t.win.untilCalls(1)).respond(200, listed([]));
    await discovery;
    expect(t.session.ownership).toBeNull();
    expect(t.session.view().visible).toBe(false);
    const pressed = t.session.submit();
    (await t.win.untilCalls(2)).respond(201, issuedPayload(K2));
    (await t.win.untilCalls(3)).respond(201, committedPayload(K2));
    expect(await pressed).toMatchObject({ kind: 'created' });
    expect(issuances(t)).toHaveLength(1);
  });

  it('nothing about ownership reaches browser storage', async () => {
    const t = setup();
    await recoverCommittedBeside(t, [], notFound);
    const stored = t.memory.getItem(CREATION_STORAGE_KEY) ?? '';
    expect(stored).not.toContain(K1);
    expect(stored).not.toContain('Original A');
  });
});

// WP04A-F5 — a completion of the form's own original (Discard newer changes,
// a Review changes handoff the receiver acquired, an unchanged recovered
// draft) releases ownership only once the host has actually retired its form
// (formRetired). A host that could not retire it keeps the guard, so the
// old draft never sits behind an ordinary Create.
describe('WP04A-F5 — ownership release follows actual form retirement', () => {
  async function completeByDiscard(t) {
    await recoverCommittedBeside(t, []);
    expect(t.session.ownership).toEqual({ operationId: K1, state: S.CREATED, held: true });
    await t.session.discardDraft();
    expect(t.host.created).toHaveLength(1);
  }

  it('a completion whose host could not retire the form keeps the original guarded; only Create another continues', async () => {
    const t = setup({ dirty: true });
    t.host.adapter.formRetired = () => false;
    await completeByDiscard(t);
    expect(t.session.ownership).toEqual({ operationId: K1, state: S.CREATED, held: true });
    expect(t.session.current).toMatchObject({ operationId: K1, state: S.CREATED });
    await expectOrdinaryCreateSendsNothing(t);
    expect(issuances(t)).toHaveLength(0);
    const another = runCreationAction(t.session, 'create-another');
    (await t.win.untilCalls(3)).respond(201, issuedPayload(K2));
    (await t.win.untilCalls(4)).respond(201, committedPayload(K2));
    expect(await another).toMatchObject({ kind: 'created' });
    expect(issuances(t)).toHaveLength(1);
  });

  it('a retirement answer that throws is not a retirement', async () => {
    const t = setup({ dirty: true });
    t.host.adapter.formRetired = () => { throw new Error('host'); };
    await completeByDiscard(t);
    expect(t.session.ownership.held).toBe(true);
    await expectOrdinaryCreateSendsNothing(t);
  });

  it('a host success path that failed keeps the guard unless the form was retired', async () => {
    const t = setup({ dirty: true });
    t.host.adapter.onCreated = async (payload) => { t.host.created.push(payload); throw new Error('host'); };
    t.host.adapter.formRetired = () => false;
    await completeByDiscard(t);
    expect(t.session.ownership.held).toBe(true);
    await expectOrdinaryCreateSendsNothing(t);
  });

  it('during the host success path the form is not retained (its close resets it); a retired form is then released', async () => {
    const t = setup({ dirty: true });
    let retired = null;
    const during = [];
    const onCreated = t.host.adapter.onCreated;
    t.host.adapter.onCreated = async (...args) => {
      during.push(t.session.retainsDraft());
      retired = true;
      return onCreated(...args);
    };
    t.host.adapter.formRetired = () => retired === true;
    await completeByDiscard(t);
    expect(during).toEqual([false]);
    expect(t.session.ownership).toEqual({ operationId: K1, state: S.CREATED, held: false });
    expect(t.session.current).toBeNull();
    t.host.adapter.draftDirty = () => false;
    const pressed = t.session.submit();
    (await t.win.untilCalls(3)).respond(201, issuedPayload(K2));
    (await t.win.untilCalls(4)).respond(201, committedPayload(K2));
    expect(await pressed).toMatchObject({ kind: 'created' });
    expect(issuances(t)).toHaveLength(1);
  });

  it('an in-session creation completed by a host that could not retire its form becomes the held original', async () => {
    const t = setup();
    t.host.adapter.formRetired = () => false;
    t.session.associate(null);
    const discovery = t.session.discover();
    (await t.win.untilCalls(1)).respond(200, listed([]));
    await discovery;
    const pressed = t.session.submit();
    (await t.win.untilCalls(2)).respond(201, issuedPayload(K2));
    (await t.win.untilCalls(3)).respond(201, committedPayload(K2));
    expect(await pressed).toMatchObject({ kind: 'created' });
    expect(t.session.ownership).toMatchObject({ operationId: K2, held: true });
    await expectOrdinaryCreateSendsNothing(t);
  });
});
