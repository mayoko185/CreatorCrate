/**
 * Detailed native job report in the Processing dialog: offered only where the
 * job's status says a report was published (summary first), so a job without
 * one asks for nothing; each section read only once opened, one page at a
 * time, each page replacing the last; navigation, retry, expiry and refusals
 * visible. Uses a purpose-built DOM shim (no jsdom dependency in this
 * project).
 */
import { afterEach, describe, expect, it, vi } from 'vitest';
import { offerProcessingJobReport } from '../src/static/processing.js';

function makeDocument() {
  const document = {
    createElement(tag) {
      const listeners = new Map();
      const node = {
        tagName: tag.toUpperCase(),
        ownerDocument: document,
        children: [],
        parent: null,
        dataset: {},
        hidden: false,
        disabled: false,
        open: false,
        textContent: '',
        attributes: {},
        get isConnected() { return this.parent ? this.parent.isConnected : this.connected === true; },
        append(...nodes) {
          for (const child of nodes) {
            child.parent = node;
            node.children.push(child);
          }
        },
        replaceChildren(...nodes) {
          node.children = [];
          node.append(...nodes);
        },
        setAttribute(name, value) { node.attributes[name] = String(value); },
        addEventListener(type, listener) { listeners.set(type, listener); },
        dispatch(type) { listeners.get(type)?.(); },
      };
      return node;
    },
  };
  return document;
}

const all = (node) => [node, ...node.children.flatMap(all)];

function response(payload, status = 200) {
  return { ok: status < 400, status, json: async () => payload };
}

const SUMMARY = { outputs: 1, sources: 3, members: 0, diagnostics: 1, identities: { state: 'recorded', count: 2 } };
const PUBLISHED = { state: 'published', summary: SUMMARY, detail: 'available' };

describe('Processing job report', () => {
  afterEach(() => vi.unstubAllGlobals());

  function mounted() {
    const document = makeDocument();
    const body = document.createElement('div');
    body.connected = true;
    body.__ccProcessingReportJob = 'job-1';
    return { document, body, root: { dataset: { csrf: 'token' } } };
  }

  const sectionsOf = (body) => all(body.children[0]).filter((node) => node.dataset.processingReportSection);
  const entries = (section) => all(section).filter((node) => node.tagName === 'LI').map((node) => node.textContent);
  const button = (section, name) => all(section).find((node) => node.dataset.processingReportNav === name);
  const status = (section) => all(section).find((node) => node.attributes.role === 'status').textContent;

  it('asks for nothing for a job whose status names no report, as for every deployed job', () => {
    const fetch = vi.fn();
    vi.stubGlobal('fetch', fetch);
    for (const report of [undefined, null, { state: 'pending' }]) {
      const { body, root } = mounted();
      offerProcessingJobReport(root, body, { id: 'job-1', state: 'succeeded', report });
      expect(body.children).toHaveLength(0);
    }
    expect(fetch).not.toHaveBeenCalled();
  });

  it('shows the summary from the status, an expired detail as expired, and reads nothing', () => {
    const fetch = vi.fn();
    vi.stubGlobal('fetch', fetch);
    const { body, root } = mounted();
    offerProcessingJobReport(root, body, { id: 'job-1', report: { ...PUBLISHED, detail: 'expired' } });
    const texts = all(body).map((node) => node.textContent).filter(Boolean);
    expect(texts).toEqual([
      'Detailed report: 1 archive, 3 sources, 0 members, 2 registered identities, 1 diagnostic.',
      'The detailed report is no longer available.',
    ]);
    expect(fetch).not.toHaveBeenCalled();
  });

  it('reads a section only once opened, one page at a time, each replacing the last, back and forth', async () => {
    const pages = {
      'section=sources': {
        section: 'sources', items: [{ ordinal: 0, asset_id: 4, path: 'a.png' }, { ordinal: 1, asset_id: 5, path: 'b.png' }],
        total: 3, next: { position: 2, offset: 0 }, summary: SUMMARY,
      },
      'section=sources&position=2&offset=0': { section: 'sources', items: [{ ordinal: 2, asset_id: 6, path: 'c.png' }], total: 3, next: null, summary: SUMMARY },
      'section=identities': {
        section: 'identities', items: [{ ordinal: 0, role: 'artifact', entity_id: 9007199254740991 }, { ordinal: 0, role: 'asset', entity_id: 12 }],
        total: 2, next: null, summary: SUMMARY,
      },
      'section=diagnostics': {
        section: 'diagnostics', items: [{ index: 0, offset: 0, length: 6, complete: false, text: 'abc' }],
        total: 1, next: { position: 0, offset: 3 }, summary: SUMMARY,
      },
      'section=diagnostics&position=0&offset=3': {
        section: 'diagnostics', items: [{ index: 0, offset: 3, length: 6, complete: true, text: 'déf' }], total: 1, next: null, summary: SUMMARY,
      },
    };
    const fetch = vi.fn(async (url) => response({ ok: true, report: pages[url.split('?')[1]] }));
    vi.stubGlobal('fetch', fetch);
    const { body, root } = mounted();
    offerProcessingJobReport(root, body, { id: 'job-1', report: PUBLISHED });
    const sections = sectionsOf(body);
    expect(sections.map((node) => node.dataset.processingReportSection)).toEqual(['artifacts', 'sources', 'identities', 'diagnostics']);
    expect(fetch).not.toHaveBeenCalled();

    const sources = sections[1];
    sources.open = true;
    sources.dispatch('toggle');
    await vi.waitFor(() => expect(entries(sources)).toEqual(['a.png (asset 4)', 'b.png (asset 5)']));
    expect(status(sources)).toBe('Showing 1–2 of 3.');
    expect([button(sources, 'previous').hidden, button(sources, 'next').hidden]).toEqual([true, false]);
    button(sources, 'next').dispatch('click');
    await vi.waitFor(() => expect(entries(sources)).toEqual(['c.png (asset 6)']));
    expect(status(sources)).toBe('Showing 3–3 of 3.');
    expect([button(sources, 'previous').hidden, button(sources, 'next').hidden]).toEqual([false, true]);
    button(sources, 'previous').dispatch('click');
    await vi.waitFor(() => expect(entries(sources)).toEqual(['a.png (asset 4)', 'b.png (asset 5)']));

    const identities = sections[2];
    identities.open = true;
    identities.dispatch('toggle');
    await vi.waitFor(() => expect(entries(identities)).toEqual(['Item 0: artifact 9007199254740991', 'Item 0: asset 12']));

    const diagnostics = sections[3];
    diagnostics.open = true;
    diagnostics.dispatch('toggle');
    await vi.waitFor(() => expect(entries(diagnostics)).toEqual(['abc']));
    button(diagnostics, 'next').dispatch('click');
    await vi.waitFor(() => expect(entries(diagnostics)).toEqual(['déf']));
    expect(all(diagnostics).find((node) => node.tagName === 'LI').dataset.processingReportContinued).toBe('true');
    expect(fetch.mock.calls.map(([url]) => url.split('?')[1])).toEqual([
      'section=sources', 'section=sources&position=2&offset=0', 'section=sources',
      'section=identities', 'section=diagnostics', 'section=diagnostics&position=0&offset=3',
    ]);
  });

  it('shows a refusal, retries a temporary one on request, and never retries an expired one', async () => {
    const replies = [
      response({ ok: false, error: { code: 'PROCESSING_REPORT_BUSY', message: 'busy' } }, 503),
      response({ ok: true, report: { section: 'sources', items: [{ ordinal: 0, asset_id: 1, path: 'a.png' }], total: 1, next: null, summary: SUMMARY } }),
      response({ ok: false, error: { code: 'PROCESSING_REPORT_EXPIRED', message: 'gone' } }, 410),
    ];
    vi.stubGlobal('fetch', vi.fn(async () => replies.shift()));
    const { body, root } = mounted();
    offerProcessingJobReport(root, body, { id: 'job-1', report: PUBLISHED });
    const [, sources, , diagnostics] = sectionsOf(body);
    sources.open = true;
    sources.dispatch('toggle');
    await vi.waitFor(() => expect(status(sources)).toBe('Too many report pages are being read. Try again.'));
    expect(button(sources, 'retry').hidden).toBe(false);
    button(sources, 'retry').dispatch('click');
    await vi.waitFor(() => expect(entries(sources)).toEqual(['a.png (asset 1)']));
    diagnostics.open = true;
    diagnostics.dispatch('toggle');
    await vi.waitFor(() => expect(status(diagnostics)).toBe('The detailed report is no longer available.'));
    expect(button(diagnostics, 'retry').hidden).toBe(true);
  });

  it('drops a page that arrives after its result was replaced', async () => {
    let answer;
    vi.stubGlobal('fetch', vi.fn(() => new Promise((resolve) => { answer = resolve; })));
    const { body, root } = mounted();
    offerProcessingJobReport(root, body, { id: 'job-1', report: PUBLISHED });
    const sources = sectionsOf(body)[1];
    sources.open = true;
    sources.dispatch('toggle');
    await vi.waitFor(() => expect(answer).toBeTypeOf('function'));
    body.__ccProcessingReportJob = 'job-2';
    answer(response({ ok: true, report: { section: 'sources', items: [{ ordinal: 0, path: 'a.png' }], total: 1, next: null, summary: SUMMARY } }));
    await new Promise((resolve) => { setTimeout(resolve, 10); });
    expect(entries(sources)).toEqual([]);
  });
});
