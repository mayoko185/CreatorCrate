// The catalogue client and the paged delivery beneath it, against a stand-in
// connection: the shares of the read slots, one page held at a time, what
// ends a read, joined continuations, and what a failure tells the page that
// asked. What the reads mean is Core's, tested against the real worker
// (tests/helpers/catalogue-core.js, native/creatorcrate-native).
import { describe, expect, it } from 'vitest';
import { CatalogueReadError, createCatalogueReads } from '../src/native/catalogue-client.js';
import { nativeJobChannel } from '../src/native/job-delivery.js';
import { requestAuthorizer, runWithRequestAuthority } from '../src/native/request-authority.js';
import { WorkerErrorResponse, readJobReply } from '../src/native/worker-protocol.js';
import { NODE_COMMUNICATION } from '../src/native/worker-supervisor.js';

const flush = async (turns = 8) => { for (let turn = 0; turn < turns; turn += 1) await new Promise((resolve) => { setImmediate(resolve); }); };

// Serves retained results of `records`, `perPage` a page, as the worker does:
// every reply passes the client's own reply validation, and a page or answer
// stays charged until its consumer has finished.
function connection({ records = [[1, 0, 0]], perPage = 2, hold = () => false, answer = () => undefined } = {}) {
  const sent = [];
  const held = [];
  const reads = new Map();
  const charged = { now: 0, peak: 0 };
  let next = 0;
  const reply = (type, fields) => {
    const own = answer(type, fields, sent);
    if (own !== undefined) return own;
    if (type.startsWith('catalogue_') || type === 'recovery_view') {
      next += 1;
      reads.set(next, { type, held: hold(type) });
      return { type: 'read', read_id: next, state: 'pending', owner: String(100 + next) };
    }
    const read = reads.get(fields.read_id);
    if (type === 'read_release') return { type: 'read', read_id: fields.read_id, state: 'released' };
    if (type === 'read_query') {
      if (read.held && hold(read.type)) return { type: 'read', read_id: fields.read_id, state: 'pending' };
      const result = read.type === 'recovery_view'
        ? { type: 'recovery_view', page: { processing_restricted: false, unadopted_legacy: { groups: 0, files: 0, gated: false }, entries: [], next: null } }
        : { delivery: 'paged', bytes: records.length, format: 1 };
      return { type: 'read', read_id: fields.read_id, state: 'completed', result };
    }
    const end = Math.min(records.length, fields.offset + perPage);
    return { type: 'read_page', read_id: fields.read_id, offset: fields.offset, next: end, records: structuredClone(records.slice(fields.offset, end)) };
  };
  const worker = {
    state: 'ready',
    jobs: true,
    recovery: true,
    correlated: true,
    session: '42',
    fence() {},
    async jobRequest(type, fields, options = {}) {
      options.beforeWrite?.();
      sent.push({ type, fields, owner: options.owner });
      options.onWrite?.();
      await null;
      const answered = reply(type, fields);
      if (answered instanceof Error) throw answered;
      const message = readJobReply({ id: 1, ...answered }, { id: 1, type, ...fields });
      if (type !== 'read_page') return options.consume(message);
      charged.now += 1;
      charged.peak = Math.max(charged.peak, charged.now);
      try {
        return await options.consume(message);
      } finally {
        charged.now -= 1;
      }
    },
  };
  return { worker, sent, held, charged, types: () => sent.map(({ type }) => type) };
}

const ids = (worker) => createCatalogueReads({ channel: () => nativeJobChannel(worker) }).assets.ids(7);
const assets = (count) => Array.from({ length: count }, (_, index) => [6, index + 1]);

describe('paged catalogue reads', () => {
  it('takes every page in order for its owner, one at a time, then releases the read', async () => {
    const { worker, sent, charged, types } = connection({ records: assets(5) });
    expect(await ids(worker)).toEqual([1, 2, 3, 4, 5]);
    expect(types()).toEqual(['catalogue_assets', 'read_query', 'read_page', 'read_page', 'read_page', 'read_release']);
    expect(sent.filter(({ type }) => type === 'read_page').map(({ fields, owner }) => [fields.offset, owner])).toEqual([[0, '101'], [2, '101'], [4, '101']]);
    expect(sent.at(-1).owner).toBe('101');
    expect(charged.peak).toBe(1);
    expect(nativeJobChannel(worker).communication()).toMatchObject({ readsInFlight: 0, pagedReadsInFlight: 0, readOwners: 0 });
  });

  it('holds one page of a read at most, so the decoding allowance is what every page is served from', () => {
    // Four reads at once, one page each, beside every other protected reply.
    expect(NODE_COMMUNICATION.total).toBe(175_900_304);
    expect(NODE_COMMUNICATION.protectedDecoded).toBe(26_738_688);
    expect(4 * NODE_COMMUNICATION.decodedCharge * 64 * 1024).toBeLessThan(NODE_COMMUNICATION.protectedDecoded);
  });

  it('joins continued strings of the record they precede and refuses strings that belong to none', async () => {
    const texts = (records) => createCatalogueReads({ channel: () => nativeJobChannel(connection({ records }).worker) }).projects.options();
    expect(await texts([['ab'], ['cd'], ['e'], [16, [2], [1]], [16, 2, 'plain'], ['x'], [16, 3, [1]]]))
      .toEqual([{ id: 'abcd', title: 'e' }, { id: 2, title: 'plain' }, { id: 3, title: 'x' }]);
    for (const records of [
      [[16, 1, 'a'], ['left over']],
      [['one'], ['two'], [16, 1, [1]]],
      [[16, 1, [1]]],
      [['two', 'values'], [16, 1, [1]]],
    ]) {
      await expect(texts(records)).rejects.toMatchObject({ status: 503, code: 'read_page_invalid' });
    }
  });

  it('delivers nothing of a page that is not the one asked for, and releases the read', async () => {
    const pages = [
      { type: 'read_page', read_id: 1, offset: 2, next: 3, records: [[6, 1]] },
      { type: 'read_page', read_id: 9, offset: 0, next: 3, records: [[6, 1]] },
      { type: 'read_page', read_id: 1, offset: 0, next: 0, records: [[6, 1]] },
      { type: 'read_page', read_id: 1, offset: 0, next: 99, records: [[6, 1]] },
      { type: 'read_page', read_id: 1, offset: 0, next: 3, records: [] },
      { type: 'read_page', read_id: 1, offset: 0, next: 3, records: [{ id: 1 }] },
    ];
    for (const page of pages) {
      const { worker, types } = connection({ records: assets(3), answer: (type) => (type === 'read_page' ? page : undefined) });
      await expect(ids(worker), JSON.stringify(page)).rejects.toBeInstanceOf(CatalogueReadError);
      expect(types().at(-1)).toBe('read_release');
      expect(nativeJobChannel(worker).communication()).toMatchObject({ readsInFlight: 0, readOwners: 0 });
    }
  });

  it('refuses a retained result of another format or beyond the ceiling', async () => {
    for (const result of [
      { delivery: 'paged', bytes: 3, format: 2 },
      { delivery: 'paged', bytes: 32 * 1024 * 1024 + 1, format: 1 },
      { type: 'asset_presence', present: true },
    ]) {
      const { worker, types } = connection({
        answer: (type, fields) => (type === 'read_query' ? { type: 'read', read_id: fields.read_id, state: 'completed', result } : undefined),
      });
      await expect(ids(worker)).rejects.toMatchObject({ status: 503 });
      expect(types()).toEqual(['catalogue_assets', 'read_query', 'read_release']);
    }
  });

  it('reads a result that expired before its last page again from its beginning', async () => {
    let expired = false;
    const { worker, types } = connection({
      records: assets(5),
      answer(type, fields) {
        if (type !== 'read_page' || fields.offset === 0 || expired) return undefined;
        expired = true;
        return new WorkerErrorResponse({ code: 'read_expired', message: 'no longer retained', id: null });
      },
    });
    expect(await ids(worker)).toEqual([1, 2, 3, 4, 5]);
    expect(types().filter((type) => type === 'catalogue_assets')).toHaveLength(2);
  });

  it('keeps paged reads within half of the slots and waiting places while other reads pass them', async () => {
    let holding = true;
    const { worker, sent } = connection({ records: assets(1), hold: (type) => holding && type === 'catalogue_assets' });
    const channel = nativeJobChannel(worker);
    const paged = Array.from({ length: 4 + 32 }, () => ids(worker));
    await flush();
    expect(sent.filter(({ type }) => type === 'catalogue_assets')).toHaveLength(4);
    expect(channel.communication()).toMatchObject({ readsInFlight: 4, pagedReadsInFlight: 4, readWaiters: 32 });
    await expect(ids(worker)).rejects.toMatchObject({ status: 503, code: 'native_busy', message: expect.stringContaining('busy') });
    const scope = { scope: { project_id: 7, directory: '7-p', archived: false } };
    const others = await Promise.all(Array.from({ length: 12 }, () => channel.read('recovery_view', scope, { pollMs: 1 })));
    expect(others).toHaveLength(12);
    expect(channel.communication()).toMatchObject({ readsInFlight: 4, pagedReadsInFlight: 4 });
    holding = false;
    expect(await Promise.all(paged)).toEqual(Array.from({ length: 36 }, () => [1]));
    expect(channel.communication()).toMatchObject({ readsInFlight: 0, pagedReadsInFlight: 0, readWaiters: 0 });
  });
});

describe('what a failed catalogue read tells its page', () => {
  const failing = (code) => connection({
    answer: (type, fields) => (type === 'read_query'
      ? { type: 'read', read_id: fields.read_id, state: 'failed', error: { code, message: 'internal detail /data/app.db' } }
      : undefined),
  });

  it('answers a result beyond the ceiling with 422 and directs narrowing filters, promising nothing of the page size', async () => {
    const { worker, types } = failing('read_snapshot_too_large');
    const failure = await ids(worker).catch((err) => err);
    expect(failure).toMatchObject({ status: 422, code: 'read_snapshot_too_large' });
    expect(failure.message).toMatch(/Narrow the filters/);
    expect(failure.message).toMatch(/smaller page size may not be enough/);
    expect(types().at(-1)).toBe('read_release');
  });

  it('answers storage that could not be allocated, and any other failure, with 503 and no detail', async () => {
    for (const code of ['read_snapshot_allocation_failed', 'read_unavailable', 'catalogue_unavailable']) {
      const failure = await ids(failing(code).worker).catch((err) => err);
      expect(failure).toMatchObject({ status: 503, code });
      expect(failure.message).not.toMatch(/internal|app\.db/);
    }
  });

  const REFUSALS = [
    'unauthenticated', 'session_expired', 'csrf_invalid', 'authority_stale', 'authority_required', 'authority_mismatch',
    'authorization_consumed',
  ];

  it.each(REFUSALS)('leaves "%s", a refusal of the request itself, as it is', async (code) => {
    const { worker, types } = connection();
    const { assets: read } = createCatalogueReads({ channel: () => nativeJobChannel(worker) });
    // Denied by the owner before anything is sent.
    const denying = requestAuthorizer({ withAuthority: async () => ({ denied: code }) }, () => ({}));
    // Refused by the worker the request was presented to.
    const refused = connection({
      answer: (type) => (type === 'catalogue_assets' ? new WorkerErrorResponse({ code, message: 'refused', id: 1 }) : undefined),
    });
    const { assets: presented } = createCatalogueReads({ channel: () => nativeJobChannel(refused.worker) });
    for (const ask of [
      () => runWithRequestAuthority(denying, () => read.ids(7)),
      () => runWithRequestAuthority(denying, () => read.has(7, 1)),
      () => presented.ids(7),
      () => presented.has(7, 1),
    ]) {
      const failure = await ask().catch((err) => err);
      expect(failure).toBeInstanceOf(WorkerErrorResponse);
      expect(failure).not.toBeInstanceOf(CatalogueReadError);
      expect(failure.code).toBe(code);
      expect(failure.status).toBeUndefined();
    }
    expect(types()).toEqual([]);
  });

  it('asks nothing for a page or page size that is no finite number, and for every row only when told to', async () => {
    const { worker, sent, types } = connection();
    const { assets: project, library, releases } = createCatalogueReads({ channel: () => nativeJobChannel(worker) });
    const asking = {
      project: (paging) => project.page({ id: 7 }, paging),
      library: (paging) => library.page(paging),
      release: (paging) => releases.managedAssets(3, { page: 1, pageSize: 25, ...paging }),
    };
    for (const [name, ask] of Object.entries(asking)) {
      for (const value of [Number.NaN, Infinity, -Infinity, null, '25']) {
        await expect(ask({ pageSize: value }), `${name} pageSize ${value}`).rejects.toBeInstanceOf(TypeError);
        await expect(ask({ page: value }), `${name} page ${value}`).rejects.toBeInstanceOf(TypeError);
      }
    }
    await expect(releases.managedAssets(3, { page: 1 })).rejects.toBeInstanceOf(TypeError);
    expect(types()).toEqual([]);

    for (const ask of Object.values(asking)) await ask({ pageSize: 10 }).catch(() => {});
    for (const ask of Object.values(asking)) await ask({ pageSize: 'all' }).catch(() => {});
    const sizes = sent.filter(({ type }) => type.startsWith('catalogue_')).map(({ fields }) => JSON.parse(JSON.stringify(fields.query)).page_size);
    expect(sizes).toEqual([10, 10, 10, null, null, null]);
  });

  it('refuses what is no category rather than reading every category', async () => {
    const { worker, types } = connection();
    const { releases } = createCatalogueReads({ channel: () => nativeJobChannel(worker) });
    for (const categoryId of [Number.NaN, 0, -1, 1.5, '1', [1]]) {
      await expect(releases.managedAssets(3, { categoryId, page: 1, pageSize: 25 })).rejects.toBeInstanceOf(TypeError);
    }
    expect(types()).toEqual([]);
  });

  it('asks nothing for what is no id', async () => {
    const { worker, types } = connection();
    const reads = createCatalogueReads({ channel: () => nativeJobChannel(worker) });
    expect(await reads.projects.find('7')).toBeNull();
    expect(await reads.projects.named(['7', 0, -1, 1.5])).toEqual(new Map());
    expect(await reads.projects.categories(0)).toBeNull();
    expect(await reads.projects.primaryImage('7')).toBeNull();
    expect(await reads.assets.named([null, 'x', 2 ** 53])).toEqual([]);
    expect(await reads.assets.context(0)).toBeNull();
    expect(await reads.assets.ids(-1)).toEqual([]);
    expect(await reads.assets.has(7, 1.5)).toBe(false);
    expect(await reads.releases.managedAssets(1e300, {})).toBeNull();
    expect(await reads.processing.preset('7')).toBeNull();
    expect(await reads.processing.watermark(0)).toBeNull();
    expect(await reads.books.find('7')).toBeNull();
    expect(await reads.books.chaptersOf(0)).toBeNull();
    expect(await reads.books.chapter(-1)).toEqual({ chapter: null, book: null });
    expect(await reads.books.contents(1.5)).toEqual({ book: null, entries: [], unplaced: 0 });
    expect(await reads.books.pageTexts(3, ['x'])).toEqual(new Map());
    expect(await reads.notes.find('7')).toBeNull();
    expect(await reads.notes.of({ chapterId: 0 })).toBeNull();
    expect(await reads.notes.hierarchy(1.5)).toBeNull();
    expect(await reads.notes.related(-1)).toBeNull();
    expect(await reads.notes.revisions('7')).toBeNull();
    expect(await reads.notes.revision(7, 0)).toEqual({ revision: null });
    expect(types()).toEqual([]);
  });
});
