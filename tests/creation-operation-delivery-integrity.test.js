// ID-F1 / F3 — what the web layer hands to Core of a keyed creation is exactly
// what was verified and fingerprinted: neither the caller's input or context
// nor an adapter's own objects can change it afterwards, and no handle but the
// one minted for a delivery is one. What Core then admits and completes is
// tested with it (native/creatorcrate-native/src/persistence/creation/tests.rs).
import { describe, it, expect, beforeEach } from 'vitest';
import {
  CreationAdapterContractError, CreationAdmissionError, CreationContextError, CreationInputError, createCreationOperationOrchestrator,
  defineCreationAdapter,
} from '../src/services/creation-operation-orchestrator.js';
import { encodeFingerprintFields } from '../src/services/creation-operation-service.js';
import { createCreationServiceDouble } from './helpers/native-authentication-double.js';

const TYPE = 'fixture.item.create';
const SCOPE = 'items';
const operator = (username) => ({ enabled: true, authenticated: true, username });

describe('integrity of a verified delivery', () => {
  let service;
  let seen;
  let canonicalize;
  let logged;

  const adapter = (overrides = {}) => defineCreationAdapter({
    operationType: TYPE,
    refusalCodes: ['ITEM_REFUSED'],
    parseScope: (raw) => (raw === SCOPE || raw === 'others' ? raw : null),
    authorizeScope: () => true,
    canonicalize: (input, options) => canonicalize(input, options),
    presentNativeResult: ({ entity }) => entity,
    ...overrides,
  });
  const orchestratorOf = (...adapters) => createCreationOperationOrchestrator({
    service, adapters, applicationLogger: { warn: (record) => logged.push(record), error: (record) => logged.push(record) },
  });
  const ownerOf = ({ username }) => service.deriveOwnerKey({ kind: 'operator', identity: username });
  // No ledger: whether an operation exists is not this layer's to know.
  const ticketOf = (ownerKey, targetScope = SCOPE, operationType = TYPE) => service.reconstructTicket({
    operationId: 'ab'.repeat(16), generation: 'cd'.repeat(16), ownerKey, operationType, targetScope, admissionDeadline: Date.now() + 60_000,
  });
  const request = (input, context = { auth: operator('admin') }, ownerKey = ownerOf(operator('admin'))) => ({
    ticket: ticketOf(ownerKey), ownerKey, operationType: TYPE, scope: SCOPE, input, context,
  });
  // What Core is handed of a delivery.
  async function delivered(orchestrator, handle) {
    let told;
    await orchestrator.completeNatively(handle, async (delivery) => { told = delivery; return { disposition: 'not-run' }; });
    return told;
  }

  beforeEach(() => {
    service = createCreationServiceDouble({ installation: 'integrity' });
    seen = [];
    logged = [];
    canonicalize = (input, { context }) => {
      seen.push(context);
      return { intent: input, fingerprintFields: [['title', input.title], ['parts', { list: input.parts ?? [] }]] };
    };
  });

  it('hands on the verified claims, the content as it was and the fingerprint of it, whatever becomes of the input', async () => {
    const orchestrator = orchestratorOf(adapter());
    const bytes = Buffer.from('ab');
    const input = { title: 'A', parts: ['x', 'y'], nested: { deep: [{ value: 1 }] }, bytes };
    const { disposition, delivery } = orchestrator.verifyNativeDelivery(request(input));
    expect(disposition).toBe('verified');
    input.title = 'B';
    input.parts.push('z');
    input.nested.deep[0].value = 2;
    bytes[0] = 0;
    const told = await delivered(orchestrator, delivery);
    expect(told.intent).toEqual({ title: 'A', parts: ['x', 'y'], nested: { deep: [{ value: 1 }] }, bytes: Buffer.from('ab') });
    expect(told.canonical).toEqual(Buffer.from(encodeFingerprintFields([['title', 'A'], ['parts', { list: ['x', 'y'] }]])));
    expect(told.fingerprint.digest).toBe(service.computeFingerprint(TYPE, told.canonical).payloadFingerprint);
    expect(told.claims).toMatchObject({ operationId: 'ab'.repeat(16), ownerKey: ownerOf(operator('admin')), operationType: TYPE, targetScope: SCOPE });
    for (const part of [told, told.claims, told.fingerprint, told.intent, told.intent.parts, told.intent.nested.deep[0]]) expect(Object.isFrozen(part)).toBe(true);
    // Each delivery of the same handle has a copy of its own.
    told.canonical.fill(0);
    told.intent.bytes.fill(0);
    const again = await delivered(orchestrator, delivery);
    expect(again.intent.bytes).toEqual(Buffer.from('ab'));
    expect(service.computeFingerprint(TYPE, again.canonical).payloadFingerprint).toBe(told.fingerprint.digest);
  });

  it('keeps content and order exact: whitespace, empty values and a "__proto__" member stay data', async () => {
    const orchestrator = orchestratorOf(adapter());
    const input = JSON.parse('{ "title": " A\\r\\n ", "parts": ["", " "], "__proto__": { "polluted": true } }');
    const told = await delivered(orchestrator, orchestrator.verifyNativeDelivery(request(input)).delivery);
    expect(told.intent.title).toBe(' A\r\n ');
    expect(Object.getOwnPropertyDescriptor(told.intent, '__proto__').value).toEqual({ polluted: true });
    expect(told.intent.polluted).toBeUndefined();
    const digest = async (parts) => (await delivered(orchestrator, orchestrator.verifyNativeDelivery(request({ title: 'A', parts })).delivery)).fingerprint.digest;
    expect(await digest(['a', 'b'])).not.toBe(await digest(['b', 'a']));
  });

  it('refuses an intent that cannot be detached', () => {
    const cyclic = { title: 'A' };
    cyclic.self = cyclic;
    for (const input of [cyclic, { title: 'A', fn: () => {} }, { title: 'A', at: new Date() }, { title: 'A', get live() { return 1; } }, { title: 'A', n: NaN }]) {
      expect(() => orchestratorOf(adapter()).verifyNativeDelivery(request(input))).toThrow(CreationAdapterContractError);
    }
  });

  it('accepts only the handle it minted, and nothing of one names its content', async () => {
    const orchestrator = orchestratorOf(adapter());
    const { delivery } = orchestrator.verifyNativeDelivery(request({ title: 'A' }));
    expect(Object.keys(delivery).sort()).toEqual(['operationId', 'operationType', 'scope']);
    const deliver = async () => { throw new Error('delivered'); };
    for (const forged of [{ ...delivery }, Object.freeze({ ...delivery }), Object.create(delivery), null, 'x']) {
      // eslint-disable-next-line no-await-in-loop
      await expect(orchestrator.completeNatively(forged, deliver)).rejects.toThrow(CreationAdmissionError);
    }
    await expect(orchestratorOf(adapter()).completeNatively(delivery, deliver)).rejects.toThrow(CreationAdmissionError);
  });

  it('gives an adapter the narrow, frozen context of the request alone, taken at once', () => {
    const orchestrator = orchestratorOf(adapter());
    const context = { auth: { ...operator('admin'), csrfToken: 'secret' }, extra: { list: [1] } };
    orchestrator.verifyNativeDelivery(request({ title: 'A' }, context));
    context.auth.username = 'someone-else';
    context.extra.list.push(2);
    expect(seen).toEqual([{ auth: operator('admin'), extra: { list: [1] } }]);
    expect(() => { seen[0].auth.username = 'x'; }).toThrow(TypeError);
    orchestrator.verifyNativeDelivery(request({ title: 'A' }, { auth: { enabled: false, authenticated: false, visitorSecret: 's' } }));
    expect(seen[1]).toEqual({ auth: { enabled: false, authenticated: false } });
  });

  it('refuses a context that names another operator than the owner, and one it cannot own', () => {
    const orchestrator = orchestratorOf(adapter());
    expect(orchestrator.verifyNativeDelivery(request({ title: 'A' }, { auth: operator('bob') }))).toEqual({ disposition: 'not-found' });
    expect(orchestrator.verifyNativeDelivery(request({ title: 'A' }, { auth: { enabled: true, authenticated: false } }))).toEqual({ disposition: 'not-found' });
    for (const context of [{ session: new Map() }, { fn: () => {} }, { at: new Date() }, { auth: Object.create({ enabled: true }) }, { get live() { return 1; } }]) {
      expect(() => orchestrator.verifyNativeDelivery(request({ title: 'A' }, context))).toThrow(CreationContextError);
    }
    expect(seen).toEqual([]);
  });

  it('refuses a ticket of another owner, type or scope before anything is made of the input', () => {
    const orchestrator = orchestratorOf(adapter());
    const own = request({ title: 'A' });
    const bob = ownerOf(operator('bob'));
    expect(orchestrator.verifyNativeDelivery({ ...own, ownerKey: bob, context: { auth: operator('bob') } })).toEqual({ disposition: 'not-found' });
    expect(orchestrator.verifyNativeDelivery({ ...own, scope: 'others' })).toMatchObject({ disposition: 'ticket-mismatch', code: 'TICKET_SCOPE_MISMATCH' });
    expect(orchestrator.verifyNativeDelivery({ ...own, ticket: ticketOf(own.ownerKey, SCOPE, 'fixture.other.create') }))
      .toMatchObject({ disposition: 'ticket-mismatch', code: 'TICKET_TYPE_MISMATCH' });
    expect(orchestrator.verifyNativeDelivery({ ...own, operationType: 'fixture.other.create' })).toEqual({ disposition: 'unsupported-type' });
    expect(seen).toEqual([]);
  });

  it('answers a malformed submission with its fields, and refuses an asynchronous hook', async () => {
    canonicalize = () => { throw new CreationInputError('Malformed.', { fields: { title: 'Required.', 'bad name!': 'x' } }); };
    expect(orchestratorOf(adapter()).verifyNativeDelivery(request({}))).toMatchObject({ disposition: 'input-invalid', message: 'Malformed.', fields: { title: 'Required.' } });
    canonicalize = () => Promise.reject(Object.assign(new Error('late'), { code: 'LATE' }));
    expect(() => orchestratorOf(adapter()).verifyNativeDelivery(request({}))).toThrow(CreationAdapterContractError);
    await new Promise((resolve) => { setImmediate(resolve); });
    expect(logged).toEqual([expect.objectContaining({
      event: 'creation.adapter.deferred_settled', context: expect.objectContaining({ hook: 'canonicalize', settlement: 'rejected', errorCode: 'LATE' }),
    })]);
    expect(() => adapter({ canonicalize: async () => ({}) })).toThrow(CreationAdapterContractError);
  });

  it('registers one adapter of a type, with everything a delivery needs', () => {
    expect(() => orchestratorOf(adapter(), adapter())).toThrow(/Duplicate/);
    for (const missing of ['parseScope', 'authorizeScope', 'canonicalize', 'presentNativeResult']) {
      expect(() => adapter({ [missing]: undefined }), missing).toThrow(CreationAdapterContractError);
    }
    expect(() => adapter({ refusalCodes: ['CLOSED_BY_OWNER'] })).toThrow(CreationAdapterContractError);
  });

  it('logs a delivery that failed without its ticket, owner or content', async () => {
    const orchestrator = orchestratorOf(adapter());
    const submitted = request({ title: 'TOP-SECRET' });
    const { delivery } = orchestrator.verifyNativeDelivery(submitted);
    const told = await orchestrator.completeNatively(delivery, async () => { throw new Error('TOP-SECRET lost'); });
    expect(told).toMatchObject({ disposition: 'outcome-unknown', retryable: true });
    const text = JSON.stringify(logged);
    expect(text).toContain('creation.native.delivery_failed');
    for (const secret of [submitted.ticket, submitted.ownerKey, 'TOP-SECRET']) expect(text).not.toContain(secret);
  });
});
