// WP04A-4 — the generic `host.beforeDiscovery` hook: a host may settle
// something of its own before discovery looks for earlier submissions.
// Discovery never lists before that settles, also when a Create press is what
// starts it, and runs whatever the settlement's outcome. WP04A-F1: the
// standalone New Page no longer uses it (app-dialogs.js
// appDialogTakeOverNativeForm never closes a rendered ticket); the last case
// is the guarantee it relies on instead: a page's own unsettled native ticket
// is listed and offered, never adopted, and fences a new creation.
// Deterministic: every request is a barrier.
import { describe, expect, it } from 'vitest';
import {
  CREATION_DISCOVERY_STATES as D,
  createCreationOperationRegistry,
} from '../src/static/client/creation-operation.js';
import {
  committedPayload, createFakeWindow, createHost, deferred, flush, issuedPayload,
} from './helpers/creation-client-harness.js';

const TYPE = 'notes.page.create';
const SCOPE = 'book:1';
const OP1 = 'a'.repeat(32);
const NATIVE = 'c'.repeat(32);

function setup(beforeDiscovery) {
  const win = createFakeWindow();
  const registry = createCreationOperationRegistry(win, { now: () => 1_800_000_000_000 });
  const host = createHost({ entries: [['bookId', '1'], ['title', 'Standalone'], ['content', '\n\tExact  \n']], action: '/notes' });
  host.adapter.requiresDiscovery = true;
  host.adapter.draftDirty = () => true;
  host.adapter.beforeDiscovery = beforeDiscovery;
  const session = registry.session('notes:book:1', { operationType: TYPE, scope: SCOPE });
  session.attach(host.adapter);
  return { win, registry, host, session };
}

const listed = (operations) => ({
  status: 'ok', creation: { disposition: 'listed', operations, nextCursor: null, counts: { accepted: 0, unused: operations.length } },
});
const listings = (t) => t.win.calls.filter((call) => call.method === 'GET' && call.url.startsWith('/creation-operations?'));

describe('WP04A-4 — discovery waits for the page’s own native ticket to be settled', () => {
  it('lists only after the settlement answered; the closed native ticket is not offered', async () => {
    const settled = deferred();
    const t = setup(() => settled.promise);
    const discovery = t.session.discover();
    await flush();
    expect(listings(t)).toHaveLength(0);
    expect(t.session.discoveryState()).toBe(D.PENDING);
    settled.resolve();
    (await t.win.untilCalls(1)).respond(200, listed([]));
    expect(await discovery).toMatchObject({ state: D.COMPLETE });
    expect(t.session.view().visible).toBe(false);
  });

  it('a Create press while it settles waits, then creates under the controller’s own key', async () => {
    const settled = deferred();
    const t = setup(() => settled.promise);
    const created = t.session.submit();
    await flush();
    expect(t.win.calls).toHaveLength(0);
    settled.resolve();
    (await t.win.untilCalls(1)).respond(200, listed([]));
    (await t.win.untilCalls(2)).respond(201, issuedPayload(OP1));
    const delivery = await t.win.untilCalls(3);
    expect(delivery.url).toBe('/notes');
    expect(delivery.init.headers['Idempotency-Key']).toBe(issuedPayload(OP1).creation.ticket);
    expect([...delivery.body.entries()]).toEqual([['bookId', '1'], ['title', 'Standalone'], ['content', '\n\tExact  \n']]);
    delivery.respond(201, committedPayload(OP1));
    expect(await created).toMatchObject({ kind: 'created' });
  });

  it('a settlement that fails still lets discovery run; an unsettled native ticket is offered, never adopted', async () => {
    const t = setup(() => Promise.reject(new Error('close failed')));
    const discovery = t.session.discover();
    (await t.win.untilCalls(1)).respond(200, listed([{ operationId: NATIVE, category: 'unused', issuedAt: 1_800_000_000_000, currentTimeline: true }]));
    const found = await discovery;
    expect(found.state).toBe(D.UNRESOLVED);
    expect(t.session.current).toBeNull();
    expect(found.candidates.map((item) => item.operationId)).toEqual([NATIVE]);
    // Offered, it fences a new creation until resolved.
    expect(await t.session.submit()).toMatchObject({ kind: 'refused', reason: 'unresolved-candidates' });
  });

  it('a host without the hook discovers at once', async () => {
    const t = setup(undefined);
    const discovery = t.session.discover();
    (await t.win.untilCalls(1)).respond(200, listed([]));
    expect(await discovery).toMatchObject({ state: D.COMPLETE });
  });
});
