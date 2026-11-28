// ID-05 — client regressions found while integrating the production Notes
// creation dialogs with the shared controller (creation-operation.js):
//   1. a typed pre-admission refusal (`input-invalid`, e.g. Project Create Note
//      without a location) is shown as a refusal and the issued operation is
//      fenced with an atomic Close, never left as "couldn't confirm";
//   2. a form holding only its untouched defaults (after Discard draft, or a
//      replaced host) has no "newer changes", so a recovered original
//      completes normally instead of offering a Review of an empty draft.
import { describe, expect, it } from 'vitest';
import {
  CREATION_MESSAGES,
  CREATION_STATES as S,
  classifyCreationDisposition,
  createCreationOperationRegistry,
} from '../src/static/client/creation-operation.js';
import {
  committedPayload, createFakeWindow, createHost, dispositionPayload, flush, issuedPayload,
} from './helpers/creation-client-harness.js';

const TYPE = 'notes.page.create';
const SCOPE = 'book:1';
const OP1 = 'a'.repeat(32);
const OP2 = 'b'.repeat(32);
const DRAFT = [['bookId', '1'], ['title', 'A'], ['content', 'Body\n\t \n']];
const DEFAULTS = [['bookId', '1'], ['title', ''], ['content', '']];

function setup({ draftDirty = false } = {}) {
  const win = createFakeWindow();
  const registry = createCreationOperationRegistry(win, { now: () => 1_800_000_000_000 });
  const host = createHost({ entries: DRAFT, action: '/notes' });
  host.adapter.resetDraft = () => { host.resets += 1; host.draft = DEFAULTS.map((entry) => [...entry]); };
  if (draftDirty) {
    // As app-dialogs.js: dirty unless the form serializes exactly as its defaults.
    host.adapter.draftDirty = () => JSON.stringify(host.draft) !== JSON.stringify(DEFAULTS);
  }
  const session = registry.session('notes:book:1', { operationType: TYPE, scope: SCOPE });
  session.attach(host.adapter);
  return { win, registry, host, session };
}

async function startCreate(t, operationId = OP1) {
  const before = t.win.calls.length;
  const pending = t.session.submit();
  (await t.win.untilCalls(before + 1)).respond(201, issuedPayload(operationId));
  const delivery = await t.win.untilCalls(before + 2);
  return { pending, delivery };
}

describe('ID-05 input-invalid: a refusal before admission is fenced, never "unconfirmed"', () => {
  it('classifies input-invalid with its first-response fields (delivery only)', () => {
    const fields = { targetContainer: 'Choose a Book or Chapter for this Note.' };
    expect(classifyCreationDisposition({ disposition: 'input-invalid', fields })).toMatchObject({
      state: S.UNCONFIRMED, note: 'inputInvalid', inputInvalid: true, bound: false, fields,
    });
    expect(classifyCreationDisposition({ disposition: 'input-invalid', fields }, { purpose: 'status' }).fields).toBeNull();
  });

  it('shows the fields as a refusal, Closes the same operation, and lets the corrected draft start a new one', async () => {
    const t = setup();
    const { pending, delivery } = await startCreate(t);
    delivery.respond(400, dispositionPayload('input-invalid', { fields: { targetContainer: 'Choose a Book or Chapter for this Note.' } }));
    const close = await t.win.untilCalls(3);
    expect(close.url).toBe('/creation-operations/close');
    expect(close.init.headers['Idempotency-Key']).toBe(delivery.init.headers['Idempotency-Key']);
    // The refusal is shown before the Close answers.
    expect(t.host.rejected).toHaveLength(1);
    expect(t.host.rejected[0].fields).toEqual({ targetContainer: 'Choose a Book or Chapter for this Note.' });
    close.respond(200, { status: 'ok', creation: { disposition: 'closed' } });
    expect(await pending).toMatchObject({ kind: 'rejected', state: S.CLOSED });
    const view = t.session.view();
    expect(view.messages).toEqual([CREATION_MESSAGES.inputRefused]);
    expect(view.tone).toBe('error');
    expect(t.host.unresolved).toEqual([]);
    // Corrected: a new operation under a new key.
    t.host.draft = [...DRAFT, ['targetContainer', 'chapter:2']];
    const next = t.session.submit();
    const issue = await t.win.untilCalls(4);
    expect(issue.url).toBe('/creation-operations');
    issue.respond(201, issuedPayload(OP2));
    const second = await t.win.untilCalls(5);
    expect(second.init.headers['Idempotency-Key']).not.toBe(delivery.init.headers['Idempotency-Key']);
    second.respond(201, committedPayload(OP2));
    await next;
    expect(t.host.created).toHaveLength(1);
  });

  it('an uncertain Close keeps the original unresolved; a changed draft cannot start another', async () => {
    const t = setup();
    const { pending, delivery } = await startCreate(t);
    delivery.respond(400, dispositionPayload('input-invalid', { fields: { title: 'x' } }));
    (await t.win.untilCalls(3)).respondRaw(502);
    expect(await pending).toMatchObject({ kind: 'unresolved', state: S.UNCONFIRMED });
    expect(t.session.view().messages).toContain(CREATION_MESSAGES.inputInvalid);
    t.host.draft = [...DRAFT, ['extra', '1']];
    expect(await t.session.submit()).toMatchObject({ kind: 'refused', reason: 'unresolved-original' });
    await flush();
    expect(t.win.calls.filter((call) => call.url === '/creation-operations')).toHaveLength(1);
    expect(t.session.view().actions.map((action) => action.id)).toContain('close');
  });
});

describe('ID-05 untouched draft: no newer changes to keep after Discard draft or host replacement', () => {
  it('a discarded draft, then the original confirmed created: completes normally (no Review of an empty draft)', async () => {
    const t = setup({ draftDirty: true });
    const { pending, delivery } = await startCreate(t);
    delivery.reject();
    await pending;
    await t.session.discardDraft();
    expect(t.host.resets).toBe(1);
    expect(t.session.view().messages).toContain(CREATION_MESSAGES.draftDiscarded);
    expect(t.session.draftChanged()).toBe(false);
    // Still the original's: Create from the discarded draft starts nothing.
    expect(await t.session.submit()).toMatchObject({ kind: 'refused', reason: 'unresolved-original' });
    const retry = t.session.retryOriginal();
    const resend = await t.win.untilCalls(3);
    expect([...resend.body.entries()]).toEqual(DRAFT);
    resend.respond(200, committedPayload(OP1, { replayed: true }));
    await retry;
    expect(t.host.created).toHaveLength(1);
    expect(t.session.current).toBeNull();
  });

  it('newer edits after the loss still stay unsaved beside the created original', async () => {
    const t = setup({ draftDirty: true });
    const { pending, delivery } = await startCreate(t);
    delivery.reject();
    await pending;
    t.host.draft = [['bookId', '1'], ['title', 'B'], ['content', 'Body B\n']];
    const check = t.session.checkResult();
    (await t.win.untilCalls(3)).respond(200, committedPayload(OP1, { replayed: true }));
    await check;
    expect(t.session.current.state).toBe(S.CREATED);
    expect(t.host.created).toHaveLength(0);
    expect(t.session.view().messages).toEqual([CREATION_MESSAGES.createdChanged]);
    expect(t.session.retainsDraft()).toBe(true);
  });

  it('a host without draftDirty keeps the qualified behaviour (a discarded draft counts as changed)', async () => {
    const t = setup();
    const { pending, delivery } = await startCreate(t);
    delivery.reject();
    await pending;
    await t.session.discardDraft();
    expect(t.session.draftChanged()).toBe(true);
  });
});
