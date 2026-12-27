// The connected composition's frontend side of native authentication, over
// stand-ins for the host's authentication client and job connection: outcome
// and infrastructure classification, the admission bound, retained-ownership
// exhaustion ending the session, live transitions (precommit conflict,
// adoption failure, uncertain commitment settled from the standing), CSRF
// token comparison, and request-bound authority carried by the job channel
// (issuance included). The actual application across process boundaries is
// qualified separately under the release worker's --serve entrypoint.
import { describe, expect, it, vi } from 'vitest';
import { createNativeAuthority, NativeAuthorityUnavailableError, credentialProblems } from '../src/auth/native-authority.js';
import { createNativeSecurityTransitions } from '../src/auth/native-security-transitions.js';
import { tokensMatch } from '../src/middleware/native-auth.js';
import { authorityAction, authorityTarget, runWithRequestAuthority, requestAuthorizer } from '../src/native/request-authority.js';
import { nativeJobChannel } from '../src/native/job-delivery.js';
import { WorkerErrorResponse } from '../src/native/worker-protocol.js';

const busy = () => Object.assign(new Error('busy'), { code: 'busy', sent: false });

function client(overrides = {}) {
  return {
    usage: () => ({ retained: 0, retainedCredential: 0 }),
    standing: async () => ({ outcome: 'standing', enabled: true, operational: true }),
    ...overrides,
  };
}

describe('native authority', () => {
  it('classifies answered login outcomes and treats everything else as unavailability', async () => {
    const answers = [
      { outcome: 'session_issued', token: 't1', expires_at: 5 },
      { outcome: 'refused', refusal: { code: 'throttled', retry_after_ms: 1000 } },
      { outcome: 'uncertain' },
      { outcome: 'failed', error: { code: 'service_failed' } },
    ];
    const authority = createNativeAuthority({ connection: null, client: client({ login: async () => answers.shift() }) });
    expect(await authority.login({ username: 'u', password: 'p' })).toEqual({ ok: true, token: 't1', expiresAt: 5 });
    expect(await authority.login({ username: 'u', password: 'p' })).toEqual({ ok: false, code: 'throttled', retryAfterMs: 1000 });
    expect(await authority.login({ username: 'u', password: 'p' })).toEqual({ ok: false, code: 'uncertain' });
    await expect(authority.login({ username: 'u', password: 'p' })).rejects.toBeInstanceOf(NativeAuthorityUnavailableError);

    const closed = createNativeAuthority({
      connection: null, client: client({ lookup: async () => { throw Object.assign(new Error('closed'), { code: 'closed' }); } }),
    });
    await expect(closed.resolveSession('t')).rejects.toMatchObject({ name: 'NativeAuthorityUnavailableError', code: 'closed' });
  });

  it('answers no session as null, and a visitor derivation refused in enabled mode as null', async () => {
    const authority = createNativeAuthority({
      connection: null,
      client: client({
        lookup: async () => ({ outcome: 'no_session' }),
        visitorCsrf: async () => ({ outcome: 'denied', code: 'mode_mismatch' }),
      }),
    });
    expect(await authority.resolveSession('t')).toBeNull();
    expect(await authority.visitorCsrf({ visitor: 'v', submitted: 'x' })).toBeNull();
  });

  // The approved allowance covers the session's 16 admitted
  // requests only, so nothing beyond them is queued, timed or retained.
  it('answers sustained saturation beyond the session bound at once as retryable busy, holding nothing', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'setInterval'] });
    try {
      const admitted = [];
      let refused = 0;
      const authority = createNativeAuthority({
        connection: null,
        client: client({
          login: () => {
            if (admitted.length >= 16) { refused += 1; return Promise.reject(busy()); }
            return new Promise((resolve) => { admitted.push(() => resolve({ outcome: 'session_issued', token: 't', expires_at: 1 })); });
          },
        }),
      });
      const timersBefore = vi.getTimerCount();
      const calls = Array.from({ length: 200 }, (_, i) => authority.login({ username: 'u', password: `secret-${i}` }).then(
        (value) => ({ value }),
        (error) => ({ error }),
      ));
      // Every excess caller is answered before any admitted request ends.
      await Promise.resolve();
      await new Promise((resolve) => { setImmediate(resolve); });
      expect(admitted).toHaveLength(16);
      expect(refused).toBe(184);
      expect(vi.getTimerCount()).toBe(timersBefore);
      for (const finish of admitted) finish();
      const settled = await Promise.all(calls);
      const busyAnswers = settled.filter(({ error }) => error?.code === 'busy');
      expect(busyAnswers).toHaveLength(184);
      expect(busyAnswers.every(({ error }) => error instanceof NativeAuthorityUnavailableError)).toBe(true);
      expect(settled.filter(({ value }) => value?.ok === true)).toHaveLength(16);
      expect(vi.getTimerCount()).toBe(timersBefore);
    } finally {
      vi.useRealTimers();
    }
  });

  it('ends the session once when retained ownership alone exhausts admission, and serves nothing after', async () => {
    const onSessionUnusable = vi.fn();
    let retained = 0;
    const authority = createNativeAuthority({
      connection: null,
      onSessionUnusable,
      client: client({
        usage: () => ({ retained, retainedCredential: 0 }),
        standing: async () => {
          retained = 16;
          throw busy();
        },
      }),
    });
    await expect(authority.standing()).rejects.toBeInstanceOf(NativeAuthorityUnavailableError);
    await expect(authority.standing()).rejects.toThrow(/retiring/);
    expect(onSessionUnusable).toHaveBeenCalledTimes(1);
  });

  it('carries the caller\'s own failure out of a held authority unclassified, and a denial without calling it', async () => {
    const own = new TypeError('caller');
    let answer = { outcome: 'authorized' };
    const authority = createNativeAuthority({
      connection: null,
      client: client({ withAuthority: async (_request, use) => use(answer, answer.outcome === 'authorized' ? { authority: 'a', authority_owner: 'o' } : null) }),
    });
    await expect(authority.withAuthority({}, { action: 'job_submit', target: {} }, () => { throw own; })).rejects.toBe(own);
    answer = { outcome: 'denied', code: 'csrf_invalid' };
    const use = vi.fn();
    expect(await authority.withAuthority({}, { action: 'job_submit', target: {} }, use)).toEqual({ denied: 'csrf_invalid' });
    expect(use).not.toHaveBeenCalled();
  });

  it('classifies transition answers, including a resolved uncertain commitment', async () => {
    const answers = [
      { outcome: 'enabled' },
      { outcome: 'refused', refusal: { code: 'invalid_new_credentials', password: ['too_short'] } },
      { outcome: 'uncertain' },
      { outcome: 'resolved', resolution: 'applied', finished: { outcome: 'enabled' } },
      { outcome: 'resolved', resolution: 'not_applied' },
    ];
    const authority = createNativeAuthority({ connection: null, client: client({ enable: async () => answers.shift() }) });
    const outcomes = [];
    for (let i = 0; i < 5; i += 1) outcomes.push((await authority.enable({})).outcome);
    expect(outcomes).toEqual(['committed', 'refused', 'uncertain', 'committed', 'not_applied']);
    expect(credentialProblems({ username_invalid: true, password: ['too_short', 'mismatch'] })).toHaveLength(3);
  });

  it('revokes every session through the owner\'s global invalidation, reporting an unconfirmed one', async () => {
    const answers = [{ outcome: 'invalidated' }, { outcome: 'uncertain' }, { outcome: 'failed', error: { code: 'service_failed' } }];
    const authority = createNativeAuthority({ connection: null, client: client({ invalidate: async () => answers.shift() }) });
    expect(await authority.invalidateSessions()).toEqual({ invalidated: true });
    expect(await authority.invalidateSessions()).toEqual({ invalidated: false, uncertain: true });
    await expect(authority.invalidateSessions()).rejects.toBeInstanceOf(NativeAuthorityUnavailableError);
  });
});

describe('native security transitions', () => {
  function harness({
    decide, standing = { enabled: true }, adoptFails = false, maintenance = 'granted', mode = false,
  } = {}) {
    const released = vi.fn();
    const calls = { decide: 0, adopt: [], block: [], standing: 0 };
    const authority = {
      enable: async () => { calls.decide += 1; return decide(); },
      sessionTransition: async () => { calls.decide += 1; return decide(); },
      standing: async () => {
        calls.standing += 1;
        if (standing instanceof Error) throw standing;
        return standing;
      },
    };
    const transitions = createNativeSecurityTransitions({
      authority,
      currentMode: () => mode,
      beginReplacement: async () => {
        if (maintenance !== 'granted') throw new Error('processing is active');
        return { release: released };
      },
      adopt: (enabled) => {
        if (adoptFails) throw new Error('graph');
        calls.adopt.push(enabled);
      },
      block: (reason) => { calls.block.push(reason); },
    });
    return { transitions, calls, released };
  }

  it('refuses before asking the owner when maintenance is refused (definite precommit failure)', async () => {
    const { transitions, calls } = harness({ decide: () => ({ outcome: 'committed' }), maintenance: 'refused' });
    expect(await transitions.enable({})).toEqual({ outcome: 'conflict' });
    expect(calls.decide).toBe(0);
  });

  it('adopts a committed transition and releases maintenance', async () => {
    const { transitions, calls, released } = harness({ decide: () => ({ outcome: 'committed' }) });
    expect(await transitions.enable({})).toEqual({ outcome: 'committed' });
    expect(calls.adopt).toEqual([true]);
    expect(released).toHaveBeenCalledTimes(1);
  });

  it('keeps a committed transition when adoption fails: blocks new requests, never reverses or restarts', async () => {
    const { transitions, calls, released } = harness({ decide: () => ({ outcome: 'committed' }), adoptFails: true });
    expect(await transitions.enable({})).toEqual({ outcome: 'adoption_failed' });
    expect(calls.block).toHaveLength(1);
    expect(calls.decide).toBe(1);
    expect(released).toHaveBeenCalledTimes(1);
  });

  // The standing read after an uncertain answer establishes
  // the present mode only, never that this transition committed or did not.
  it('adopts a standing read in the requested mode as observed, not as a confirmed commitment', async () => {
    let h = harness({ decide: () => ({ outcome: 'uncertain' }), standing: { enabled: true } });
    expect(await h.transitions.enable({})).toEqual({ outcome: 'observed_adopted', enabled: true });
    expect(h.calls.decide).toBe(1);
    expect(h.calls.adopt).toEqual([true]);
    expect(h.calls.block).toEqual([]);

    h = harness({ decide: () => ({ outcome: 'uncertain' }), standing: { enabled: false }, mode: true });
    expect(await h.transitions.disable('t', {})).toEqual({ outcome: 'observed_adopted', enabled: false });
    expect(h.calls.adopt).toEqual([false]);
  });

  it('leaves the transition unresolved when the standing still reads the previous mode, adopting and blocking nothing', async () => {
    const h = harness({ decide: () => ({ outcome: 'uncertain' }), standing: { enabled: false } });
    expect(await h.transitions.enable({})).toEqual({ outcome: 'unresolved' });
    expect(h.calls.adopt).toEqual([]);
    expect(h.calls.block).toEqual([]);
    expect(h.calls.decide).toBe(1);
  });

  it('blocks, without claiming a saved change, when the standing cannot be read or the observed mode cannot be adopted', async () => {
    let h = harness({ decide: () => ({ outcome: 'uncertain' }), standing: new Error('no standing') });
    expect(await h.transitions.enable({})).toEqual({ outcome: 'unresolved_blocked' });
    expect(h.calls.block).toHaveLength(1);
    expect(h.calls.adopt).toEqual([]);

    h = harness({ decide: () => ({ outcome: 'uncertain' }), standing: { enabled: true }, adoptFails: true });
    expect(await h.transitions.enable({})).toEqual({ outcome: 'observed_adoption_failed', enabled: true });
    expect(h.calls.block).toHaveLength(1);
    expect(h.calls.decide).toBe(1);
  });

  it('settles a lost answer after maintenance from the standing too, never repeating or reversing it', async () => {
    let h = harness({
      decide: () => { throw new NativeAuthorityUnavailableError('lost'); },
      standing: { enabled: false },
    });
    expect(await h.transitions.enable({})).toEqual({ outcome: 'unresolved' });
    expect(h.calls.adopt).toEqual([]);

    h = harness({
      decide: () => { throw new NativeAuthorityUnavailableError('lost'); },
      standing: { enabled: true },
    });
    expect(await h.transitions.enable({})).toEqual({ outcome: 'observed_adopted', enabled: true });
    expect(h.calls.decide).toBe(1);
  });

  it('a transition refused busy before anything was sent is a definite precommit failure; the standing is not read', async () => {
    const h = harness({
      decide: () => { throw new NativeAuthorityUnavailableError('busy', { code: 'busy' }); },
    });
    expect(await h.transitions.enable({})).toEqual({ outcome: 'busy' });
    expect(h.calls.standing).toBe(0);
    expect(h.calls.adopt).toEqual([]);
    expect(h.calls.block).toEqual([]);
    expect(h.released).toHaveBeenCalledTimes(1);
  });

  it('passes a refusal through without adoption', async () => {
    const h = harness({ decide: () => ({ outcome: 'refused', refusal: { code: 'already_enabled' } }) });
    expect(await h.transitions.enable({})).toEqual({ outcome: 'refused', refusal: { code: 'already_enabled' } });
    expect(h.calls.adopt).toEqual([]);
  });
});

describe('CSRF token comparison', () => {
  it('fails closed on malformed, non-ASCII, absent or mismatched tokens', () => {
    expect(tokensMatch('abc', 'abc')).toBe(true);
    expect(tokensMatch('abd', 'abc')).toBe(false);
    expect(tokensMatch('ébc', 'abc')).toBe(false);
    expect(tokensMatch('é'.repeat(3), 'abcdef')).toBe(false);
    expect(tokensMatch(undefined, 'abc')).toBe(false);
    expect(tokensMatch(['abc'], 'abc')).toBe(false);
    expect(tokensMatch('', '')).toBe(false);
  });
});

describe('request-bound native authority', () => {
  it('names the protected action of each request as the worker requires it', () => {
    expect(authorityAction('job_submit', {})).toBe('job_submit');
    expect(authorityAction('job_proceed', { proceed: true })).toBe('job_proceed');
    expect(authorityAction('job_proceed', { proceed: false })).toBeNull();
    expect(authorityAction('job_query', {}, '900')).toBeNull();
    expect(authorityAction('job_query', {})).toBe('job_query');
    expect(authorityAction('creation_issue', {})).toBe('creation_issue');
    expect(authorityAction('creation_resume', {})).toBe('creation_resume');
    expect(authorityAction('job_release', {})).toBeNull();
    expect(authorityTarget('creation_issue', { submission: 4, operation_type: 'settings.tag.create', scope: 'tags', issuance: 'ordinary' }))
      .toEqual({ submission: 4, operationType: 'settings.tag.create', scope: 'tags', issuance: 'ordinary', operation: undefined });
    expect(authorityTarget('job_submit', { submission: 3, job: { kind: 'archive', project: '7' } }))
      .toEqual({ submission: 3, kind: 'archive', project: '7' });
  });

  function connection(answer) {
    const sent = [];
    let id = 0;
    const worker = {
      state: 'ready', jobs: true, recovery: true, correlated: true, session: '42',
      fence() {},
      jobRequest(type, fields, options = {}) {
        const refusal = options.beforeWrite?.();
        if (refusal) return Promise.reject(Object.assign(refusal, { sent: false }));
        id += 1;
        sent.push({ type, fields, owner: options.owner });
        options.onWrite?.();
        const consume = options.consume ?? ((reply) => reply);
        return Promise.resolve().then(() => answer(type, fields)).then((reply) => consume(reply));
      },
    };
    return { worker, sent };
  }

  const ISSUED = { disposition: 'issued', ticket: 'ticket-1', capability: 'deliver', operation_id: 'op', issued_at: 1, admission_deadline: 2 };

  it('sends an issuance under the request\'s own authority, then reads and releases its result as the delivery owner', async () => {
    const { worker, sent } = connection((type, fields) => {
      if (type === 'creation_issue') return { job_id: 5, state: 'queued', owner: '910' };
      if (type === 'job_query') return { job_id: 5, state: 'succeeded', result: { creation_ticket: ISSUED } };
      return { job_id: fields.job_id, state: 'succeeded' };
    });
    const authorized = [];
    const authorize = async (action, target, send) => {
      authorized.push({ action, target });
      return send({ authority: 'A1', authority_owner: 'O1' });
    };
    const outcome = await runWithRequestAuthority(authorize, () => nativeJobChannel(worker).issue('creation_issue', {
      operationType: 'settings.tag.create', scope: 'tags', issuance: 'ordinary',
    }));
    expect(outcome).toMatchObject({ disposition: 'issued', ticket: 'ticket-1' });
    expect(authorized.map(({ action }) => action)).toEqual(['creation_issue']);
    expect(sent.map(({ type, fields, owner }) => [type, fields.authority ?? null, owner ?? null])).toEqual([
      ['creation_issue', 'A1', null],
      ['job_query', null, '910'],
      ['job_release', null, '910'],
    ]);
  });

  it('sends nothing when the request\'s authority is denied', async () => {
    const { worker, sent } = connection(() => { throw new Error('not reached'); });
    const denied = requestAuthorizer({ withAuthority: async () => ({ denied: 'csrf_invalid' }) }, () => ({}));
    await expect(runWithRequestAuthority(denied, () => nativeJobChannel(worker).issue('creation_prepare', {
      operationType: 'notes.book.create', scope: 'books', issuance: 'exclusive',
    }))).rejects.toBeInstanceOf(WorkerErrorResponse);
    expect(sent).toEqual([]);
  });

  it('authorizes submissions one after another so they reach the worker in sequence order', async () => {
    let job = 0;
    const { worker, sent } = connection((type) => {
      if (type === 'job_submit') { job += 1; return { job_id: job, state: 'queued', owner: String(900 + job) }; }
      return { state: 'running' };
    });
    const channel = nativeJobChannel(worker);
    let calls = 0;
    const authorize = async (_action, _target, send) => {
      calls += 1;
      // The first authorization is the slower one.
      if (calls === 1) await new Promise((resolve) => { setTimeout(resolve, 20); });
      return send({ authority: `A${calls}`, authority_owner: 'O' });
    };
    await runWithRequestAuthority(authorize, () => Promise.all([
      channel.admit(7, { kind: 'recovery', project: '7' }),
      channel.admit(7, { kind: 'recovery', project: '7' }),
    ]));
    const submissions = sent.filter(({ type }) => type === 'job_submit').map(({ fields }) => [fields.submission, fields.authority]);
    expect(submissions).toEqual([[1, 'A1'], [2, 'A2']]);
  });

  // Overlapping protected status queries of one job.
  describe('request-bound status queries', () => {
    const allow = (name) => async (_action, _target, send) => send({ authority: name, authority_owner: `owner-${name}` });
    const refuse = (code) => async () => { throw new WorkerErrorResponse({ code, message: code, id: null }); };
    const answered = () => connection((_type, fields) => ({ job_id: fields.job_id, state: 'running', seenAuthority: fields.authority ?? null }));

    it('a valid request never answers for a revoked one, and a denial never reaches a valid one (either order)', async () => {
      let { worker, sent } = answered();
      let channel = nativeJobChannel(worker);
      const valid = runWithRequestAuthority(allow('session-a'), () => channel.query(9));
      const revoked = runWithRequestAuthority(refuse('authority_stale'), () => channel.query(9));
      expect((await valid).seenAuthority).toBe('session-a');
      await expect(revoked).rejects.toMatchObject({ code: 'authority_stale' });
      expect(sent.map(({ fields }) => fields.authority)).toEqual(['session-a']);

      ({ worker, sent } = answered());
      channel = nativeJobChannel(worker);
      const denied = runWithRequestAuthority(refuse('csrf_invalid'), () => channel.query(9));
      const later = runWithRequestAuthority(allow('session-b'), () => channel.query(9));
      await expect(denied).rejects.toMatchObject({ code: 'csrf_invalid' });
      expect((await later).seenAuthority).toBe('session-b');
      expect(sent.map(({ fields }) => fields.authority)).toEqual(['session-b']);
    });

    it('requests of different sessions and visitors each send their own query under their own authority', async () => {
      const { worker, sent } = answered();
      const channel = nativeJobChannel(worker);
      const callers = ['session-a', 'session-b', 'visitor-x', 'visitor-y'];
      const answers = await Promise.all(callers.map((name) => runWithRequestAuthority(allow(name), () => channel.query(9))));
      expect(answers.map(({ seenAuthority }) => seenAuthority)).toEqual(callers);
      expect(sent.filter(({ type }) => type === 'job_query').map(({ fields }) => fields.authority)).toEqual(callers);
    });

    it('authority revoked while an earlier request waits to send is refused, not answered from that request', async () => {
      const { worker, sent } = answered();
      const channel = nativeJobChannel(worker);
      let revoked = false;
      let proceed;
      const slow = async (_action, _target, send) => {
        await new Promise((resolve) => { proceed = resolve; });
        return send({ authority: 'session-a', authority_owner: 'o' });
      };
      const checked = async (_action, _target, send) => {
        if (revoked) throw new WorkerErrorResponse({ code: 'authority_stale', message: 'revoked', id: null });
        return send({ authority: 'session-b', authority_owner: 'o' });
      };
      const first = runWithRequestAuthority(slow, () => channel.query(9));
      await new Promise((resolve) => { setImmediate(resolve); });
      revoked = true;
      const second = runWithRequestAuthority(checked, () => channel.query(9));
      proceed();
      expect((await first).seenAuthority).toBe('session-a');
      await expect(second).rejects.toMatchObject({ code: 'authority_stale' });
      expect(sent).toHaveLength(1);
    });

    it('internal callers with no web request still share one query', async () => {
      const { worker, sent } = answered();
      // Written a moment later, as over a busy connection: callers join
      // only while the query waits to be written.
      const relay = worker.jobRequest;
      worker.jobRequest = (type, fields, options) => new Promise((resolve) => { setImmediate(resolve); })
        .then(() => relay(type, fields, options));
      const channel = nativeJobChannel(worker);
      const answers = await Promise.all([channel.query(9), channel.query(9), channel.query(9)]);
      expect(answers).toHaveLength(3);
      expect(sent).toHaveLength(1);
    });
  });

  // Issuance holds a delivery reservation before it enters
  // the submission order.
  it('bounds issuers before the submission order: the excess is refused busy at once and nothing accumulates', async () => {
    let job = 0;
    const { worker, sent } = connection((type, fields) => {
      if (type === 'creation_issue') { job += 1; return { job_id: job, state: 'queued', owner: String(5000 + job) }; }
      if (type === 'job_query') return { job_id: fields.job_id, state: 'succeeded', result: { creation_ticket: ISSUED } };
      return { job_id: fields.job_id, state: 'succeeded' };
    });
    const channel = nativeJobChannel(worker);
    let open;
    const opened = new Promise((resolve) => { open = resolve; });
    let authorizations = 0;
    const authorize = async (_action, _target, send) => {
      authorizations += 1;
      await opened;
      return send({ authority: 'A', authority_owner: 'O' });
    };
    const issue = () => runWithRequestAuthority(authorize, () => channel.issue('creation_issue', {
      operationType: 'settings.tag.create', scope: 'tags', issuance: 'ordinary',
    })).then((value) => ({ value }), (error) => ({ error }));
    const callers = Array.from({ length: 300 }, issue);
    await new Promise((resolve) => { setImmediate(resolve); });
    // The 256 delivery reservations are the bound; every excess caller is
    // answered at once, before anything is queued for the submission order.
    expect(channel.outstanding().deliveries).toBe(256);
    const excess = await Promise.all(callers.slice(256));
    expect(excess.every(({ error }) => error?.code === 'native_busy')).toBe(true);
    expect(authorizations).toBe(1);
    open();
    const served = await Promise.all(callers.slice(0, 256));
    expect(served.every(({ value }) => value?.disposition === 'issued')).toBe(true);
    expect(sent.filter(({ type }) => type === 'creation_issue')).toHaveLength(256);
    expect(channel.outstanding().deliveries).toBe(0);
  });

  it('issuers waiting for the submission order are released promptly when the session becomes unusable', async () => {
    const { worker, sent } = connection(() => ({ job_id: 1, state: 'queued', owner: '1' }));
    // A closed connection refuses what it has not written, as the
    // supervisor does.
    const relay = worker.jobRequest;
    worker.jobRequest = (type, fields, options) => (worker.state === 'ready'
      ? relay(type, fields, options)
      : Promise.reject(Object.assign(new Error('closed'), { code: 'closed', sent: false })));
    const channel = nativeJobChannel(worker);
    let open;
    const opened = new Promise((resolve) => { open = resolve; });
    const authorize = async (_action, _target, send) => { await opened; return send({ authority: 'A', authority_owner: 'O' }); };
    const callers = Array.from({ length: 20 }, () => runWithRequestAuthority(authorize, () => channel.issue('creation_issue', {
      operationType: 'settings.tag.create', scope: 'tags', issuance: 'ordinary',
    })).then(() => 'issued', (error) => error.code));
    await new Promise((resolve) => { setImmediate(resolve); });
    worker.state = 'closed';
    open();
    const outcomes = await Promise.all(callers);
    expect(outcomes.every((code) => code === 'native_unavailable')).toBe(true);
    expect(sent).toEqual([]);
    expect(channel.outstanding().deliveries).toBe(0);
  });

  it('an authority refused busy before anything was sent is busy, never a lost acceptance that retires the session', async () => {
    const { worker, sent } = connection(() => { throw new Error('not reached'); });
    worker.close = vi.fn(async () => {});
    const authorize = async () => { throw new NativeAuthorityUnavailableError('busy', { code: 'busy' }); };
    await expect(runWithRequestAuthority(authorize, () => nativeJobChannel(worker).issue('creation_issue', {
      operationType: 'settings.tag.create', scope: 'tags', issuance: 'ordinary',
    }))).rejects.toMatchObject({ code: 'native_busy' });
    expect(sent).toEqual([]);
    expect(worker.close).not.toHaveBeenCalled();
  });

  // A failure after acceptance never shows that nothing was
  // issued.
  describe('interrupted accepted issuance', () => {
    function accepted(queryFailure) {
      const { worker, sent } = connection((type, fields) => {
        if (type === 'creation_issue') return { job_id: 3, state: 'queued', owner: '903' };
        if (type === 'job_query') throw queryFailure;
        return { job_id: fields.job_id, state: 'succeeded' };
      });
      worker.close = vi.fn(async () => {});
      worker.exited = Promise.resolve({ code: 0 });
      const allow = async (_action, _target, send) => send({ authority: 'A', authority_owner: 'O' });
      const outcome = runWithRequestAuthority(allow, () => nativeJobChannel(worker).issue('creation_issue', {
        operationType: 'settings.tag.create', scope: 'tags', issuance: 'ordinary',
      }));
      return { worker, sent, outcome };
    }

    for (const code of ['job_expired', 'unknown_job']) {
      it(`a record no longer kept (${code}) is interrupted, and the session is kept`, async () => {
        const { worker, sent, outcome } = accepted(new WorkerErrorResponse({ code, message: code, id: 1 }));
        await expect(outcome).rejects.toMatchObject({ name: 'NativeJobError', code: 'interrupted' });
        expect(worker.close).not.toHaveBeenCalled();
        expect(sent.filter(({ type }) => type === 'creation_issue')).toHaveLength(1);
      });
    }

    it('a lost answer or closed transport is interrupted and retires the session, never issuing again', async () => {
      const lost = Object.assign(new Error('connection closed'), { code: 'closed', sent: true });
      const { worker, sent, outcome } = accepted(lost);
      await expect(outcome).rejects.toMatchObject({ name: 'NativeJobError', code: 'interrupted' });
      expect(worker.close).toHaveBeenCalledTimes(1);
      expect(sent.filter(({ type }) => type === 'creation_issue')).toHaveLength(1);
    });

    it('is presented as outcome-unknown, never as refusal, unavailability or a safe retry', async () => {
      const { createNativeCreationOperations } = await import('../src/services/native-creation-operations.js');
      const { NativeJobError } = await import('../src/native/job-delivery.js');
      const operations = createNativeCreationOperations({
        authority: {}, orchestrator: {}, repository: {}, evidenceOf: () => ({}),
        channel: () => ({ issue: async () => { throw new NativeJobError('interrupted', 'lost after acceptance'); } }),
      });
      const scoped = { issuancePreflight: () => ({ ok: true, scope: 'tags', exclusive: false, adapter: {} }) };
      const disposition = await operations.issue(scoped, 'owner', { operationType: 'settings.tag.create', scope: 'tags' });
      expect(disposition).toEqual({ disposition: 'outcome-unknown' });
    });
  });

  // An attempt whose confirmation was lost finds the operation closed: by the
  // attempt itself, or before it and for a reason of its own.
  it.each([
    ['CLOSED_BY_OWNER', { replayed: false, outcomeCode: 'CLOSED_BY_OWNER' }],
    ['CLOSED_AFTER_PEPPER_LOSS', { replayed: true, outcomeCode: 'CLOSED_AFTER_PEPPER_LOSS' }],
  ])('a Close found done as %s says so', async (code, told) => {
    const { createNativeCreationOperations } = await import('../src/services/native-creation-operations.js');
    const issue = vi.fn(async () => ({
      outcome: 'unchanged', recovered: true, standing: { operation_id: operationId, disposition: 'closed', state: 'rejected', outcome_code: code },
    }));
    const operations = createNativeCreationOperations({
      authority: {}, orchestrator: {}, repository: {}, evidenceOf: () => ({}), channel: () => ({ issue }),
    });
    const operationId = 'a'.repeat(32);
    const scoped = {
      operationTarget: () => ({ adapter: { operationType: 'settings.tag.create', ledger: 'native' }, scope: 'tags' }),
      completeStoredResults: async (_adapter, disposition) => disposition,
    };
    expect(await operations.closeById(scoped, { operationId })).toEqual({
      disposition: 'closed', operationId, operationType: 'settings.tag.create', scope: 'tags', ...told,
    });
    expect(issue).toHaveBeenCalledTimes(1);
  });
});
