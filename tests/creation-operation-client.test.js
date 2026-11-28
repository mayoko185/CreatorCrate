// ID-03 — shared creation client controller (src/static/client/creation-operation.js).
// Deterministic: every request is a barrier the test answers explicitly.
import { describe, expect, it } from 'vitest';
import {
  CREATION_MESSAGES,
  CREATION_STATES as S,
  CREATION_STORAGE_KEY,
  CREATION_TRANSITIONS,
  captureFormIntent,
  classifyCreationDisposition,
  createCreationIntent,
  createCreationOperationRegistry,
  createCreationPersistence,
  creationIntentsEqual,
  creationRequestBody,
} from '../src/static/client/creation-operation.js';
import {
  committedPayload, createFakeWindow, createHost, dispositionPayload, flush, issuedPayload, MemoryStorage,
} from './helpers/creation-client-harness.js';

const TYPE = 'fixture.widget.create';
const SCOPE = 'fixture-shelf:1';
const OP1 = 'a'.repeat(32);
const OP2 = 'b'.repeat(32);
const OP3 = 'c'.repeat(32);

function setup(options = {}) {
  const win = createFakeWindow(options);
  const registry = createCreationOperationRegistry(win, { now: () => 1_800_000_000_000 });
  const host = createHost(options.host);
  const session = registry.session(options.key ?? 'dialog:widget', { operationType: TYPE, scope: SCOPE });
  session.attach(host.adapter);
  return { win, registry, host, session };
}

const domainCalls = (win) => win.calls.filter((call) => call.url.startsWith('/fixture/'));
const bodyEntries = (call) => [...call.body.entries()];

// Issue → deliver, answering the issuance; returns the delivery barrier.
async function startCreate(t, operationId = OP1) {
  const before = t.win.calls.length;
  const pending = t.session.submit();
  const issue = await t.win.untilCalls(before + 1);
  issue.respond(201, issuedPayload(operationId));
  const delivery = await t.win.untilCalls(before + 2);
  return { pending, issue, delivery };
}

describe('creation intent', () => {
  it('keeps ordered repeated fields, exact Unicode/LF strings and explicit empties; drops transport fields', () => {
    const markdown = '\n# Título — 日本語 🌸\r\n\tline  \n\n';
    const intent = createCreationIntent({
      action: '/x', encoding: 'urlencoded',
      entries: [['_csrf', 'tok'], ['title', markdown], ['parts', 'b'], ['parts', 'a'], ['empty', ''], ['_creationOperation', 'k'], ['parts', 'b']],
    });
    expect(intent.entries).toEqual([['title', markdown], ['parts', 'b'], ['parts', 'a'], ['empty', ''], ['parts', 'b']]);
    expect(Object.isFrozen(intent) && Object.isFrozen(intent.entries) && Object.isFrozen(intent.entries[0])).toBe(true);
    const { body } = creationRequestBody(intent, globalThis);
    expect([...body.entries()]).toEqual(intent.entries.map(([n, v]) => [n, v]));
    // A delivery body is fresh each time and never mutates the intent.
    body.append('title', 'mutated');
    expect(intent.entries).toHaveLength(5);
    expect(creationIntentsEqual(intent, createCreationIntent({ action: '/x', entries: [['title', markdown], ['parts', 'b'], ['parts', 'a'], ['empty', ''], ['parts', 'b']] }))).toBe(true);
    expect(creationIntentsEqual(intent, createCreationIntent({ action: '/x', entries: [['title', markdown], ['parts', 'a'], ['parts', 'b'], ['empty', ''], ['parts', 'b']] }))).toBe(false);
    expect(creationIntentsEqual(intent, createCreationIntent({ action: '/x', entries: [['title', markdown.replace('\r\n', '\n')], ['parts', 'b'], ['parts', 'a'], ['empty', ''], ['parts', 'b']] }))).toBe(false);
  });

  it('supports multipart File identity and exact JSON bodies; refuses files in URL encoding', () => {
    const file = new File([new Uint8Array([1, 2, 3])], 'cover.png', { type: 'image/png' });
    const intent = createCreationIntent({ action: '/m', encoding: 'multipart', entries: [['title', 'x'], ['cover', file]] });
    const { body } = creationRequestBody(intent, globalThis);
    expect(body.get('cover')).toBeInstanceOf(File);
    expect(body.get('cover').name).toBe('cover.png');
    expect(creationIntentsEqual(intent, createCreationIntent({ action: '/m', encoding: 'multipart', entries: [['title', 'x'], ['cover', file]] }))).toBe(true);
    const other = new File([new Uint8Array([1, 2, 3])], 'cover.png', { type: 'image/png' });
    expect(creationIntentsEqual(intent, createCreationIntent({ action: '/m', encoding: 'multipart', entries: [['title', 'x'], ['cover', other]] }))).toBe(false);
    expect(() => createCreationIntent({ action: '/m', entries: [['cover', file]] })).toThrow(/URL-encoded/);
    const json = createCreationIntent({ action: '/j', encoding: 'json', json: '{"b":1,"a":"\\n"}' });
    expect(creationRequestBody(json)).toEqual({ body: '{"b":1,"a":"\\n"}', contentType: 'application/json' });
  });

  it('captures a form through FormData with the host request hook', () => {
    const fakeForm = { getAttribute: (name) => ({ action: '/fixture/shelves/1/widgets', method: 'post' })[name] ?? null, enctype: 'application/x-www-form-urlencoded' };
    class FakeFormData extends FormData {
      constructor() {
        super();
        this.append('_csrf', 't');
        this.append('title', 'A');
        this.append('parts', '');
      }
    }
    const intent = captureFormIntent(fakeForm, { FormData: FakeFormData, prepare: (data) => data.append('parts', 'z') });
    expect(intent).toMatchObject({ action: '/fixture/shelves/1/widgets', method: 'POST', encoding: 'urlencoded' });
    expect(intent.entries).toEqual([['title', 'A'], ['parts', ''], ['parts', 'z']]);
  });
});

describe('client state machine and dispositions', () => {
  it('declares legal transitions; terminal states have none', () => {
    for (const terminal of [S.CREATED, S.REJECTED, S.CLOSED, S.EXPIRED_UNUSED, S.DELETED_RESULT, S.REPLACED_TIMELINE]) {
      expect(CREATION_TRANSITIONS[terminal]).toEqual([]);
    }
    expect(CREATION_TRANSITIONS[S.EDITING]).not.toContain(S.CREATED);
    expect(CREATION_TRANSITIONS[S.UNCONFIRMED]).toContain(S.CHECKING);
  });

  it('maps authoritative dispositions, never treating a missing disposition as terminal', () => {
    expect(classifyCreationDisposition({ disposition: 'committed', result: { state: 'deleted' } }).state).toBe(S.DELETED_RESULT);
    expect(classifyCreationDisposition({ disposition: 'historical', state: 'committed', result: { state: 'available', location: '/w/1' } }))
      .toMatchObject({ state: S.CREATED, historical: true, location: '/w/1' });
    expect(classifyCreationDisposition({ disposition: 'historical', state: 'accepted' }).state).toBe(S.REPLACED_TIMELINE);
    expect(classifyCreationDisposition({ disposition: 'replaced-timeline' }).state).toBe(S.REPLACED_TIMELINE);
    expect(classifyCreationDisposition({ disposition: 'expired' }).state).toBe(S.EXPIRED_UNUSED);
    expect(classifyCreationDisposition({ disposition: 'payload-mismatch' }).state).toBe(S.PAYLOAD_MISMATCH);
    expect(classifyCreationDisposition({ disposition: 'missing' })).toMatchObject({ state: S.UNCONFIRMED, note: 'missing' });
    expect(classifyCreationDisposition({ disposition: 'execution-failed' }).state).toBe(S.UNCONFIRMED);
    expect(classifyCreationDisposition({ disposition: 'outcome-unknown' }).state).toBe(S.UNCONFIRMED);
    expect(classifyCreationDisposition({ disposition: 'not-found' }).state).toBe(S.RECOVERY_REQUIRED);
    expect(classifyCreationDisposition(undefined)).toBeNull();
    expect(classifyCreationDisposition({ disposition: 'something-new' }, { purpose: 'status' })).toBeNull();
  });
});

describe('ticket acquisition and dispatch (A–D)', () => {
  it('A/D: the ticket is obtained before any domain request, which then carries it', async () => {
    const t = setup();
    const pending = t.session.submit();
    const issue = await t.win.untilCalls(1);
    expect(issue.url).toBe('/creation-operations');
    expect(JSON.parse(issue.body)).toEqual({ operationType: TYPE, scope: SCOPE });
    expect(issue.headers['X-CSRF-Token']).toBe('csrf-1');
    await flush();
    expect(domainCalls(t.win)).toHaveLength(0);
    expect(t.session.current.state).toBe(S.OBTAINING_TICKET);
    issue.respond(201, issuedPayload(OP1, 'cco1.ticket-one.mac'));
    const delivery = await t.win.untilCalls(2);
    expect(delivery.url).toBe('/fixture/shelves/1/widgets');
    expect(delivery.headers['Idempotency-Key']).toBe('cco1.ticket-one.mac');
    expect(bodyEntries(delivery)).toEqual([['title', 'Draft'], ['parts', 'a'], ['parts', 'b']]);
    delivery.respond(201, committedPayload(OP1));
    expect(await pending).toMatchObject({ kind: 'created' });
    expect(t.host.created).toHaveLength(1);
    expect(t.session.current).toBeNull();
  });

  it('B: repeated activation while the ticket is pending shares one logical operation', async () => {
    const t = setup();
    const first = t.session.submit();
    const second = t.session.submit();
    const third = t.session.submit();
    expect(second).toBe(first);
    expect(third).toBe(first);
    const issue = await t.win.untilCalls(1);
    issue.respond(201, issuedPayload(OP1));
    (await t.win.untilCalls(2)).respond(201, committedPayload(OP1));
    await first;
    expect(t.win.calls.filter((call) => call.url === '/creation-operations')).toHaveLength(1);
    expect(domainCalls(t.win)).toHaveLength(1);
  });

  it('C/D: a lost issuance response sends no domain request; the next attempt issues again', async () => {
    const t = setup();
    const first = t.session.submit();
    (await t.win.untilCalls(1)).reject();
    expect(await first).toMatchObject({ kind: 'undispatched', reason: 'issuance-failed' });
    expect(domainCalls(t.win)).toHaveLength(0);
    expect(t.host.undispatched).toEqual(['issueFailed']);
    expect(t.session.current).toBeNull();
    const second = t.session.submit();
    (await t.win.untilCalls(2)).respond(201, issuedPayload(OP2));
    const delivery = await t.win.untilCalls(3);
    expect(delivery.headers['Idempotency-Key']).toBe(`cco1.t${OP2}.mac`);
    delivery.respond(201, committedPayload(OP2));
    await second;
  });

  it('distinguishes issuance refusal, serialization failure and missing transport (nothing dispatched)', async () => {
    const refused = setup();
    const pending = refused.session.submit();
    (await refused.win.untilCalls(1)).respond(400, { status: 'error', code: 'CREATION_TYPE_UNSUPPORTED', creation: { disposition: 'unsupported-type' } });
    expect(await pending).toMatchObject({ kind: 'undispatched', reason: 'issuance-failed' });

    const broken = setup();
    broken.host.adapter.serialize = () => { throw new Error('editor not ready'); };
    expect(await broken.session.submit()).toMatchObject({ kind: 'undispatched', reason: 'serialization-failed' });
    expect(broken.win.calls).toHaveLength(0);

    const offline = setup({ fetch: false });
    expect(await offline.session.submit()).toMatchObject({ kind: 'undispatched', reason: 'missing-transport' });
    expect(offline.host.undispatched).toEqual(['noTransport']);
  });

  it('an issued ticket whose delivery could not leave the page is reused for the next activation', async () => {
    const t = setup();
    const pending = t.session.submit();
    const issue = await t.win.untilCalls(1);
    // fetch disappears between issuance and dispatch: nothing was sent.
    delete t.win.fetch;
    issue.respond(201, issuedPayload(OP1));
    expect(await pending).toMatchObject({ kind: 'undispatched', reason: 'missing-transport' });
    expect(t.session.current).toMatchObject({ operationId: OP1, dispatches: 0, state: S.EDITING });
    t.win.fetch = t.win.fetchImpl;
    t.host.draft = [['title', 'Edited before anything was sent']];
    const again = t.session.submit();
    const delivery = await t.win.untilCalls(2);
    expect(delivery.headers['Idempotency-Key']).toBe(`cco1.t${OP1}.mac`);
    expect(bodyEntries(delivery)).toEqual([['title', 'Edited before anything was sent']]);
    expect(t.win.calls.filter((call) => call.url === '/creation-operations')).toHaveLength(1);
    delivery.respond(201, committedPayload(OP1));
    await again;
  });
});

describe('unknown outcomes, retry and status (E–L)', () => {
  it('E/F/G: an unknown outcome keeps the identity; Retry sends the exact original with a fresh CSRF token', async () => {
    const t = setup({ host: { entries: [['title', 'Línea 1\n\n  dos\t'], ['parts', 'x'], ['parts', ''], ['parts', 'x']] } });
    const { pending, delivery } = await startCreate(t);
    delivery.reject();
    expect(await pending).toMatchObject({ kind: 'unresolved', state: S.UNCONFIRMED });
    expect(t.session.current).toMatchObject({ operationId: OP1, state: S.UNCONFIRMED });
    const view = t.session.view();
    expect(view.messages[0]).toBe(CREATION_MESSAGES.unconfirmed);
    expect(view.actions.map((a) => a.id)).toEqual(expect.arrayContaining(['check', 'retry', 'close']));
    t.host.csrf = 'csrf-2';
    const retry = t.session.retryOriginal();
    const second = await t.win.untilCalls(3);
    expect(second.headers['Idempotency-Key']).toBe(delivery.headers['Idempotency-Key']);
    expect(second.headers['X-CSRF-Token']).toBe('csrf-2');
    expect(bodyEntries(second)).toEqual(bodyEntries(delivery));
    expect(bodyEntries(second)).toEqual([['title', 'Línea 1\n\n  dos\t'], ['parts', 'x'], ['parts', ''], ['parts', 'x']]);
    second.respond(200, committedPayload(OP1, { replayed: true }));
    expect(await retry).toMatchObject({ kind: 'created' });
    expect(t.win.calls.filter((call) => call.url === '/creation-operations')).toHaveLength(1);
  });

  it('H/I: Check result recovers a committed outcome without another creation request', async () => {
    const t = setup();
    const { pending, delivery } = await startCreate(t);
    delivery.reject();
    await pending;
    const check = t.session.checkResult();
    const status = await t.win.untilCalls(3);
    expect(status).toMatchObject({ url: '/creation-operations/status', method: 'GET' });
    expect(status.headers['Idempotency-Key']).toBe(delivery.headers['Idempotency-Key']);
    expect(status.body).toBeUndefined();
    status.respond(200, committedPayload(OP1, { replayed: true }));
    expect(await check).toMatchObject({ kind: 'created' });
    expect(domainCalls(t.win)).toHaveLength(1);
    expect(t.host.created).toHaveLength(1);
  });

  it('J: a definitive refusal keeps the draft, shows its fields and lets the corrected draft start a new operation', async () => {
    const t = setup();
    const { pending, delivery } = await startCreate(t);
    delivery.respond(422, dispositionPayload('rejected', { outcomeCode: 'WIDGET_PART_REFUSED', fields: { 'parts[1]': 'Refused.' }, fieldsRetained: false }));
    expect(await pending).toMatchObject({ kind: 'rejected' });
    expect(t.host.rejected[0]).toMatchObject({ state: S.REJECTED, fields: { 'parts[1]': 'Refused.' } });
    expect(t.host.draft).toEqual([['title', 'Draft'], ['parts', 'a'], ['parts', 'b']]);
    t.host.draft = [['title', 'Draft'], ['parts', 'a']];
    const corrected = t.session.submit();
    (await t.win.untilCalls(3)).respond(201, issuedPayload(OP2));
    const delivery2 = await t.win.untilCalls(4);
    expect(delivery2.headers['Idempotency-Key']).toBe(`cco1.t${OP2}.mac`);
    delivery2.respond(201, committedPayload(OP2));
    await corrected;
  });

  it('a replayed refusal does not invent field messages', async () => {
    const t = setup();
    const { pending, delivery } = await startCreate(t);
    delivery.respond(422, dispositionPayload('rejected', { replayed: true, fields: null, fieldsRetained: false }));
    await pending;
    expect(t.host.rejected[0]).toMatchObject({ fields: null, fieldsRetained: false });
  });

  it('K: raw and typed 500s stay unconfirmed, never terminal', async () => {
    const t = setup();
    const { pending, delivery } = await startCreate(t);
    delivery.respondRaw(500);
    expect(await pending).toMatchObject({ kind: 'unresolved', state: S.UNCONFIRMED });
    const retry = t.session.retryOriginal();
    (await t.win.untilCalls(3)).respond(500, { status: 'error', code: 'CREATION_NOT_COMMITTED', creation: { disposition: 'execution-failed', retryable: true } });
    expect(await retry).toMatchObject({ state: S.UNCONFIRMED });
    expect(t.session.view().messages).toContain(CREATION_MESSAGES.notCommitted);
  });

  it('L: a missing transport during uncertainty keeps the warning and adds a separate note', async () => {
    const t = setup();
    const { pending, delivery } = await startCreate(t);
    delivery.reject();
    await pending;
    delete t.win.fetch;
    expect(await t.session.retryOriginal()).toMatchObject({ kind: 'unresolved', state: S.UNCONFIRMED });
    const view = t.session.view();
    expect(view.messages[0]).toBe(CREATION_MESSAGES.unconfirmed);
    expect(view.messages).toContain(CREATION_MESSAGES.transportMissing);
    expect(domainCalls(t.win)).toHaveLength(1);
  });
});

describe('changed drafts, mismatch and Close (M–Q)', () => {
  it('M: a changed draft keeps both: Retry sends the original, Create does not mint a second operation', async () => {
    const t = setup();
    const { pending, delivery } = await startCreate(t);
    delivery.reject();
    await pending;
    t.host.draft = [['title', 'Newer edit'], ['parts', 'a'], ['parts', 'b']];
    expect(t.session.draftChanged()).toBe(true);
    expect(t.session.view().messages).toContain(CREATION_MESSAGES.changedDraft);
    expect(await t.session.submit()).toMatchObject({ kind: 'refused', reason: 'unresolved-original' });
    expect(t.win.calls.filter((call) => call.url === '/creation-operations')).toHaveLength(1);
    const retry = t.session.retryOriginal();
    const resend = await t.win.untilCalls(3);
    expect(bodyEntries(resend)).toEqual([['title', 'Draft'], ['parts', 'a'], ['parts', 'b']]);
    resend.respond(200, committedPayload(OP1, { replayed: true }));
    await retry;
    // The original was created; the newer edits stay (not saved to it).
    expect(t.session.current.state).toBe(S.CREATED);
    expect(t.host.created).toHaveLength(0);
    expect(t.host.draft[0]).toEqual(['title', 'Newer edit']);
    const view = t.session.view();
    expect(view.messages).toEqual([CREATION_MESSAGES.createdChanged]);
    expect(view.actions.map((a) => a.id)).toEqual(['view', 'discard']);
    t.host.allowCreateAnother = true;
    expect(t.session.view().actions.map((a) => a.id)).toEqual(['view', 'discard', 'create-another']);
    expect(t.session.retainsDraft()).toBe(true);
    // Discarding the newer edits completes the original creation normally.
    await t.session.discardDraft();
    expect(t.host.resets).toBe(1);
    expect(t.host.created).toHaveLength(1);
    expect(t.session.current).toBeNull();
  });

  it('M: an explicit Create another after a created original uses the newer draft under a new key', async () => {
    const t = setup();
    const { pending, delivery } = await startCreate(t);
    delivery.reject();
    await pending;
    t.host.draft = [['title', 'Separate one']];
    const check = t.session.checkResult();
    (await t.win.untilCalls(3)).respond(200, committedPayload(OP1, { replayed: true }));
    await check;
    expect(await t.session.createAnother()).toMatchObject({ kind: 'refused', reason: 'host-disallows' });
    t.host.allowCreateAnother = true;
    const another = t.session.createAnother();
    (await t.win.untilCalls(4)).respond(201, issuedPayload(OP2));
    const delivery2 = await t.win.untilCalls(5);
    expect(delivery2.headers['Idempotency-Key']).toBe(`cco1.t${OP2}.mac`);
    expect(bodyEntries(delivery2)).toEqual([['title', 'Separate one']]);
    delivery2.respond(201, committedPayload(OP2, { widgetId: 8 }));
    await another;
  });

  it('N: payload mismatch keeps the identity, both payloads and never auto-mints a key', async () => {
    const t = setup();
    const { pending, delivery } = await startCreate(t);
    delivery.respond(409, dispositionPayload('payload-mismatch'));
    expect(await pending).toMatchObject({ kind: 'unresolved', state: S.PAYLOAD_MISMATCH });
    await flush();
    expect(t.win.calls.filter((call) => call.url === '/creation-operations')).toHaveLength(1);
    expect(t.session.current).toMatchObject({ operationId: OP1, intentAvailable: true });
    t.host.draft = [['title', 'Changed']];
    expect(await t.session.submit()).toMatchObject({ kind: 'refused', reason: 'unresolved-original' });
    expect(t.session.view().actions.map((a) => a.id)).toEqual(expect.arrayContaining(['check', 'retry', 'close']));
    // Resolution: Close reports the original was in fact created.
    const close = t.session.closeOriginal();
    const closeCall = await t.win.untilCalls(3);
    expect(closeCall).toMatchObject({ url: '/creation-operations/close', method: 'POST' });
    closeCall.respond(200, committedPayload(OP1, { replayed: true }));
    await close;
    expect(t.session.current.state).toBe(S.CREATED);
    expect(t.host.draft).toEqual([['title', 'Changed']]);
    expect(t.win.calls.filter((call) => call.url === '/creation-operations')).toHaveLength(1);
  });

  it('O: an atomic Close that wins allows an intentional new creation with the current draft and a new key', async () => {
    const t = setup();
    const { pending, delivery } = await startCreate(t);
    delivery.reject();
    await pending;
    t.host.draft = [['title', 'Instead']];
    const close = t.session.closeOriginal();
    expect(t.session.current.state).toBe(S.CLOSING);
    (await t.win.untilCalls(3)).respond(200, { status: 'ok', creation: { disposition: 'closed', replayed: false } });
    await close;
    expect(t.session.current.state).toBe(S.CLOSED);
    expect(t.session.view().messages).toEqual([CREATION_MESSAGES.closed]);
    const fresh = t.session.submit();
    (await t.win.untilCalls(4)).respond(201, issuedPayload(OP2));
    const delivery2 = await t.win.untilCalls(5);
    expect(delivery2.headers['Idempotency-Key']).toBe(`cco1.t${OP2}.mac`);
    expect(bodyEntries(delivery2)).toEqual([['title', 'Instead']]);
    delivery2.respond(201, committedPayload(OP2));
    await fresh;
  });

  it('O: a delayed original delivery answered "closed" after Close stays closed', async () => {
    const t = setup();
    const { pending, delivery } = await startCreate(t);
    // The first delivery hangs; the user cannot close while it is sending.
    expect(await t.session.closeOriginal()).toMatchObject({ kind: 'refused' });
    delivery.respond(409, dispositionPayload('closed'));
    expect(await pending).toMatchObject({ state: S.CLOSED });
  });

  it('P: creation that wins before Close is recovered as the existing result', async () => {
    const t = setup();
    const { pending, delivery } = await startCreate(t);
    delivery.reject();
    await pending;
    const close = t.session.closeOriginal();
    (await t.win.untilCalls(3)).respond(200, committedPayload(OP1, { replayed: true }));
    expect(await close).toMatchObject({ kind: 'created' });
    expect(t.host.created).toHaveLength(1);
  });

  it('Close that is uncertain or needs recovery keeps the original ownership', async () => {
    const t = setup();
    const { pending, delivery } = await startCreate(t);
    delivery.reject();
    await pending;
    const first = t.session.closeOriginal();
    (await t.win.untilCalls(3)).respond(409, dispositionPayload('recovery-required'));
    await first;
    expect(t.session.current).toMatchObject({ operationId: OP1, state: S.RECOVERY_REQUIRED });
    const second = t.session.closeOriginal();
    (await t.win.untilCalls(4)).reject();
    await second;
    expect(t.session.current).toMatchObject({ operationId: OP1, state: S.RECOVERY_REQUIRED });
    t.host.draft = [['title', 'Something else']];
    expect(await t.session.submit()).toMatchObject({ kind: 'refused', reason: 'unresolved-original' });
    expect(t.win.calls.filter((call) => call.url === '/creation-operations')).toHaveLength(1);
  });

  it('Q: a missing status record does not establish closure', async () => {
    const t = setup();
    const { pending, delivery } = await startCreate(t);
    delivery.reject();
    await pending;
    const check = t.session.checkResult();
    (await t.win.untilCalls(3)).respond(200, { status: 'ok', creation: { disposition: 'missing', executable: false } });
    await check;
    expect(t.session.current.state).toBe(S.UNCONFIRMED);
    expect(t.session.view().messages).toContain(CREATION_MESSAGES.missing);
    t.host.draft = [['title', 'Different']];
    expect(await t.session.submit()).toMatchObject({ kind: 'refused', reason: 'unresolved-original' });
  });

  it('status "issued" says the original was not received, still without closing it', async () => {
    const t = setup();
    const { pending, delivery } = await startCreate(t);
    delivery.reject();
    await pending;
    const check = t.session.checkResult();
    (await t.win.untilCalls(3)).respond(200, { status: 'ok', creation: { disposition: 'issued', executable: true } });
    await check;
    expect(t.session.current.state).toBe(S.UNCONFIRMED);
    expect(t.session.view().messages).toContain(CREATION_MESSAGES.notReceived);
  });
});

describe('expired, deleted, historical and replaced timelines', () => {
  it('expired unused tickets permit a fresh creation; deleted results and replaced timelines need an explicit choice', async () => {
    const expired = setup();
    let started = await startCreate(expired);
    started.delivery.respond(410, dispositionPayload('expired'));
    expect(await started.pending).toMatchObject({ state: S.EXPIRED_UNUSED });
    expect(expired.session.view().messages).toEqual([CREATION_MESSAGES.expired]);

    const deleted = setup();
    started = await startCreate(deleted);
    started.delivery.respond(200, committedPayload(OP1, { replayed: true, state: 'deleted' }));
    expect(await started.pending).toMatchObject({ state: S.DELETED_RESULT });
    expect(deleted.host.created).toHaveLength(0);
    expect(await deleted.session.submit()).toMatchObject({ kind: 'refused', reason: 'explicit-create-another-required' });
    expect(deleted.session.retainsDraft()).toBe(true);

    const restored = setup();
    started = await startCreate(restored);
    started.delivery.respond(410, { status: 'error', code: 'CREATION_TIMELINE_REPLACED', creation: { disposition: 'replaced-timeline', outcomeKnown: false } });
    expect(await started.pending).toMatchObject({ state: S.REPLACED_TIMELINE });
    expect(await restored.session.submit()).toMatchObject({ kind: 'refused', reason: 'explicit-create-another-required' });
    expect(restored.session.view().messages).toEqual([CREATION_MESSAGES.replacedTimeline]);

    const historical = setup();
    started = await startCreate(historical);
    started.delivery.respond(410, { status: 'error', creation: { disposition: 'historical', state: 'committed', result: { state: 'available', location: '/fixture/widgets/3' } } });
    expect(await started.pending).toMatchObject({ kind: 'created' });
    const op = [...historical.registry.operations.values()].at(-1);
    expect(op.state).toBe(S.CREATED);
    expect(op.outcome).toMatchObject({ historical: true, location: '/fixture/widgets/3' });
    expect(historical.host.created).toHaveLength(1);
  });

  it('an unsupported or another owner\'s ticket keeps the identity as recovery-required', async () => {
    const t = setup();
    const { pending, delivery } = await startCreate(t);
    delivery.respond(404, { status: 'error', code: 'CREATION_OPERATION_NOT_FOUND', creation: { disposition: 'not-found' } });
    expect(await pending).toMatchObject({ state: S.RECOVERY_REQUIRED });
    expect(t.session.view().messages[0]).toBe(CREATION_MESSAGES.unavailableOwner);
  });
});

describe('lifecycle and stale responses (R–V)', () => {
  it('R/S: retainsDraft while unresolved; a local discard keeps the operation recovery', async () => {
    const t = setup();
    const { pending, delivery } = await startCreate(t);
    delivery.reject();
    await pending;
    expect(t.session.retainsDraft()).toBe(true);
    await t.session.discardDraft();
    expect(t.host.resets).toBe(1);
    expect(t.session.current).toMatchObject({ operationId: OP1, state: S.UNCONFIRMED });
    expect(t.session.view().messages).toContain(CREATION_MESSAGES.draftDiscarded);
    expect(t.session.view().actions.map((a) => a.id)).toEqual(['check', 'retry', 'close']);
    // A Create from the discarded draft never starts another operation.
    expect(await t.session.submit()).toMatchObject({ kind: 'refused', reason: 'unresolved-original' });
  });

  it('T: a delayed answer for an older session never touches a newer session of the same type', async () => {
    const win = createFakeWindow();
    const registry = createCreationOperationRegistry(win);
    const hostA = createHost();
    const hostB = createHost({ entries: [['title', 'B']] });
    const a = registry.session('dialog:a', { operationType: TYPE, scope: SCOPE });
    const b = registry.session('dialog:b', { operationType: TYPE, scope: 'fixture-shelf:2' });
    a.attach(hostA.adapter);
    b.attach(hostB.adapter);
    const pendingA = a.submit();
    (await win.untilCalls(1)).respond(201, issuedPayload(OP1));
    const deliveryA = await win.untilCalls(2);
    const pendingB = b.submit();
    (await win.untilCalls(3)).respond(201, issuedPayload(OP2));
    const deliveryB = await win.untilCalls(4);
    deliveryB.respond(201, committedPayload(OP2));
    await pendingB;
    expect(hostB.created).toHaveLength(1);
    deliveryA.respond(422, dispositionPayload('rejected', { fields: { title: 'No.' } }));
    await pendingA;
    expect(hostA.rejected).toHaveLength(1);
    expect(hostB.rejected).toHaveLength(0);
    expect(hostB.created).toHaveLength(1);
    expect(b.current).toBeNull();
  });

  it('T: an older operation\'s late success after the session moved on updates only that operation', async () => {
    const t = setup();
    const { pending, delivery } = await startCreate(t);
    delivery.reject();
    await pending;
    const close = t.session.closeOriginal();
    (await t.win.untilCalls(3)).respond(200, { status: 'ok', creation: { disposition: 'closed' } });
    await close;
    const oldOp = t.session.current;
    t.host.draft = [['title', 'Newer form']];
    const fresh = t.session.submit();
    (await t.win.untilCalls(4)).respond(201, issuedPayload(OP2));
    const delivery2 = await t.win.untilCalls(5);
    expect(t.session.current.operationId).toBe(OP2);
    // A stale success for the closed original cannot reopen or replace anything.
    expect(t.registry.applyOutcome(oldOp, { state: S.CREATED }, oldOp.seq)).toBe(false);
    expect(oldOp.state).toBe(S.CLOSED);
    expect(t.host.created).toHaveLength(0);
    delivery2.respond(201, committedPayload(OP2));
    await fresh;
    expect(t.host.created).toHaveLength(1);
  });

  it('U: a host replaced while status is pending (or during issuance) is shown the outcome', async () => {
    const t = setup();
    const { pending, delivery } = await startCreate(t);
    delivery.reject();
    await pending;
    const check = t.session.checkResult();
    const status = await t.win.untilCalls(3);
    const replacement = createHost();
    t.session.attach(replacement.adapter);
    expect(replacement.renders.at(-1)).toMatchObject({ state: S.CHECKING, busy: true, visible: true });
    status.respond(200, committedPayload(OP1, { replayed: true }));
    await check;
    expect(t.host.created).toHaveLength(0);
    expect(replacement.created).toHaveLength(1);

    const u = setup();
    const issuing = u.session.submit();
    const issue = await u.win.untilCalls(1);
    const next = createHost();
    u.session.attach(next.adapter);
    issue.respond(201, issuedPayload(OP3));
    const late = await u.win.untilCalls(2);
    // The intent captured before replacement is what was sent.
    expect(bodyEntries(late)).toEqual([['title', 'Draft'], ['parts', 'a'], ['parts', 'b']]);
    late.respond(201, committedPayload(OP3));
    await issuing;
    expect(next.created).toHaveLength(1);
    expect(u.host.created).toHaveLength(0);
  });

  it('V: a confirmed creation whose host refresh failed retries only the refresh', async () => {
    const t = setup();
    t.host.refreshResult = { refreshed: false };
    const { pending, delivery } = await startCreate(t);
    delivery.respond(201, committedPayload(OP1));
    await pending;
    expect(t.session.current.state).toBe(S.CREATED);
    expect(t.session.view().messages).toEqual([CREATION_MESSAGES.createdRefreshFailed]);
    expect(t.session.view().actions.map((a) => a.id)).toEqual(['view', 'refresh']);
    t.host.refreshResult = { refreshed: true };
    expect(await t.session.retryRefresh()).toEqual({ kind: 'refreshed' });
    expect(domainCalls(t.win)).toHaveLength(1);
    expect(t.win.calls).toHaveLength(2);
  });
});

describe('persistence and recovery (W–Z)', () => {
  it('stores only minimal metadata: no ticket, payload, CSRF token or draft', async () => {
    const t = setup({ host: { entries: [['title', 'SECRET-DRAFT-TEXT']] } });
    const { pending, delivery } = await startCreate(t);
    const raw = t.win.memory.getItem(CREATION_STORAGE_KEY);
    expect(JSON.parse(raw)).toEqual({ v: 1, ops: [{ id: OP1, t: TYPE, s: SCOPE, d: 1_800_000_000_000, st: 'issued', k: 'dialog:widget' }] });
    delivery.reject();
    await pending;
    const stored = t.win.memory.getItem(CREATION_STORAGE_KEY);
    expect(JSON.parse(stored).ops[0].st).toBe('dispatched');
    for (const secret of ['SECRET-DRAFT-TEXT', 'cco1', 'csrf-1', 'ticket']) expect(stored).not.toContain(secret);
    // Settled: the entry is removed.
    const check = t.session.checkResult();
    (await t.win.untilCalls(3)).respond(200, committedPayload(OP1, { replayed: true }));
    await check;
    expect(t.win.memory.getItem(CREATION_STORAGE_KEY)).toBeNull();
  });

  it('W: storage unavailable or full never blocks creation', async () => {
    for (const options of [{ storage: 'throws' }, { storage: 'missing' }]) {
      const t = setup(options);
      const { pending, delivery } = await startCreate(t);
      delivery.respond(201, committedPayload(OP1));
      expect(await pending).toMatchObject({ kind: 'created' });
      expect(t.registry.persistence.available).toBe(false);
    }
    const full = new MemoryStorage();
    full.failWrites = true;
    const t = setup({ storage: full });
    const { pending, delivery } = await startCreate(t);
    delivery.respond(201, committedPayload(OP1));
    expect(await pending).toMatchObject({ kind: 'created' });
  });

  it('X: invalid, corrupted, stale and duplicated entries are ignored', () => {
    const memory = new MemoryStorage();
    const win = { localStorage: memory };
    const persistence = createCreationPersistence(win, { now: () => 1_900_000_000_000 });
    memory.setItem(CREATION_STORAGE_KEY, '{not json');
    expect(persistence.list()).toEqual([]);
    memory.setItem(CREATION_STORAGE_KEY, JSON.stringify({ v: 2, ops: [] }));
    expect(persistence.list()).toEqual([]);
    memory.setItem(CREATION_STORAGE_KEY, JSON.stringify({ v: 1, ops: [
      { id: OP1, t: TYPE, s: SCOPE, d: 1_899_999_000_000, st: 'dispatched' },
      { id: OP1, t: TYPE, s: SCOPE, d: 1_899_999_000_000, st: 'dispatched' },
      { id: 'nope', t: TYPE, s: SCOPE, d: 1, st: 'dispatched' },
      { id: OP2, t: TYPE, s: SCOPE, d: 1_000, st: 'dispatched' },
      { id: OP3, t: TYPE, s: 'Bad Scope', d: 1_899_999_000_000, st: 'dispatched' },
      { id: OP3, t: TYPE, s: SCOPE, d: 1_899_999_000_000, st: 'dispatched', ticket: 'x' },
    ] }));
    expect(persistence.list().map((e) => e.id)).toEqual([OP1, OP3]);
  });

  it('Y: reload/restart recovers the identity from the server using stored metadata, without the payload', async () => {
    const memory = new MemoryStorage();
    memory.setItem(CREATION_STORAGE_KEY, JSON.stringify({ v: 1, ops: [{ id: OP1, t: TYPE, s: SCOPE, d: 1_800_000_000_000, st: 'dispatched', k: 'dialog:widget' }] }));
    const t = setup({ storage: memory });
    const discovery = t.session.discover();
    const listing = await t.win.untilCalls(1);
    expect(listing.url).toBe(`/creation-operations?operationType=${encodeURIComponent(TYPE)}&scope=${encodeURIComponent(SCOPE)}&limit=20`);
    listing.respond(200, { status: 'ok', creation: { disposition: 'listed', operations: [] } });
    const recover = await t.win.untilCalls(2);
    expect(recover).toMatchObject({ url: '/creation-operations/recover', method: 'POST' });
    expect(JSON.parse(recover.body)).toEqual({ operationType: TYPE, scope: SCOPE, operationId: OP1 });
    expect(recover.headers['X-CSRF-Token']).toBe('csrf-1');
    recover.respond(200, { status: 'ok', creation: { disposition: 'accepted', operationId: OP1, recoveryTicket: 'cco1.recovered.mac' } });
    await discovery;
    expect(t.session.current).toMatchObject({ operationId: OP1, ticket: 'cco1.recovered.mac', intent: null, state: S.UNCONFIRMED });
    const view = t.session.view();
    expect(view.messages).toContain(CREATION_MESSAGES.intentUnavailable);
    expect(view.actions.map((a) => a.id)).toEqual(['check', 'retry-current', 'close', 'discard', 'all']);
    // Re-entry: the current draft under the ORIGINAL key.
    const resend = t.session.retryWithCurrentDraft();
    const delivery = await t.win.untilCalls(3);
    expect(delivery.headers['Idempotency-Key']).toBe('cco1.recovered.mac');
    delivery.respond(409, dispositionPayload('payload-mismatch'));
    await resend;
    expect(t.session.current).toMatchObject({ operationId: OP1, state: S.PAYLOAD_MISMATCH });
    expect(t.win.calls.filter((call) => call.url === '/creation-operations' && call.method === 'POST')).toHaveLength(0);
  });

  it('X/Y: with storage cleared, the owner-scoped listing still finds an unresolved submission', async () => {
    const t = setup();
    const discovery = t.session.discover();
    (await t.win.untilCalls(1)).respond(200, { status: 'ok', creation: { disposition: 'listed', operations: [
      { operationId: OP2, category: 'committed' },
      { operationId: OP1, category: 'submitted-unresolved' },
      { operationId: OP3, category: 'unused' },
    ] } });
    const recover = await t.win.untilCalls(2);
    expect(JSON.parse(recover.body).operationId).toBe(OP1);
    recover.respond(200, { status: 'ok', creation: { disposition: 'accepted', operationId: OP1, recoveryTicket: 'cco1.r.mac' } });
    const result = await discovery;
    expect(result.found).toHaveLength(1);
    expect(t.win.calls).toHaveLength(2);
    expect(t.session.current.operationId).toBe(OP1);
  });

  it('Z: an operation the server does not attribute to this owner is never shown', async () => {
    const memory = new MemoryStorage();
    memory.setItem(CREATION_STORAGE_KEY, JSON.stringify({ v: 1, ops: [{ id: OP1, t: TYPE, s: SCOPE, d: 1_800_000_000_000, st: 'dispatched' }] }));
    const t = setup({ storage: memory });
    const discovery = t.session.discover();
    (await t.win.untilCalls(1)).respond(200, { status: 'ok', creation: { disposition: 'listed', operations: [] } });
    (await t.win.untilCalls(2)).respond(404, { status: 'error', code: 'CREATION_OPERATION_NOT_FOUND', creation: { disposition: 'not-found' } });
    expect((await discovery).found).toEqual([]);
    expect(t.session.current).toBeNull();
    expect(t.session.view().visible).toBe(false);
  });

  it('multiple tabs: each write re-reads, so entries from another tab are kept', () => {
    const memory = new MemoryStorage();
    const tabA = createCreationPersistence({ localStorage: memory }, { now: () => 1_800_000_000_000 });
    const tabB = createCreationPersistence({ localStorage: memory }, { now: () => 1_800_000_000_000 });
    tabA.put({ operationId: OP1, operationType: TYPE, scope: SCOPE, dispatchedAt: 1_800_000_000_000, lifecycle: 'dispatched' });
    tabB.put({ operationId: OP2, operationType: TYPE, scope: SCOPE, dispatchedAt: 1_800_000_000_000, lifecycle: 'dispatched' });
    tabA.remove(OP1);
    expect(tabB.list().map((entry) => entry.id)).toEqual([OP2]);
  });
});
