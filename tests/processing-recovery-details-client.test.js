/**
 * Recovery Details client over native recovery: what opening reads, which
 * decisions an entry offers and confirms, how results and earlier records are
 * worded, and which entry point is shown. Uses a purpose-built DOM shim (no
 * jsdom dependency in this project).
 */
import { describe, it, expect, vi } from 'vitest';
import {
  enhanceProcessingRecoveryDetails,
  RECOVERY_DETAILS_DIALOG_ID,
  RECOVERY_DETAILS_SYNC_EVENT,
  mergeNativeRecoveryPage,
  nativeCheckMessage,
  nativeDecisionMessage,
  nativeReconciliationMessage,
  nativeRecoveryErrorMessage,
  nativeRecoveryRecordStanding,
  presentNativeRecoveryEntry,
  presentNativeRecoverySummary,
  presentUnadoptedLegacy,
} from '../src/static/client/processing-recovery-details.js';

// ─── DOM shim ──────────────────────────────────────────────────────────────

function parseSelector(selector) {
  const match = selector.match(/^\[([^\]=]+)(?:="([^"]*)")?\]$/);
  if (!match) throw new Error(`Unsupported selector in test shim: ${selector}`);
  return { name: match[1], value: match[2] };
}

function makeDocument() {
  const listeners = new Map();
  const document = {
    nodeType: 9,
    activeElement: null,
    defaultView: null,
    createElement: (tag) => makeNode(document, tag),
    addEventListener(type, handler) { listeners.set(type, [...(listeners.get(type) || []), handler]); },
    dispatchEvent(event) { (listeners.get(event.type) || []).forEach((handler) => handler(event)); return true; },
    getElementById(id) { return document.body.find((node) => node.getAttribute('id') === id); },
    querySelector(selector) { return document.body.querySelector(selector); },
    querySelectorAll(selector) { return document.body.querySelectorAll(selector); },
    listeners,
  };
  document.body = makeNode(document, 'body');
  document.activeElement = document.body;
  return document;
}

// Like a browser: removing the focused element (or an ancestor) drops focus to <body>.
function blurIfRemoved(document, removed) {
  if (document.activeElement && removed.contains(document.activeElement)) document.activeElement = document.body;
}

function makeNode(document, tag, attributes = {}) {
  const attrs = new Map(Object.entries(attributes).map(([key, value]) => [key, String(value)]));
  const listeners = new Map();
  let ownText = '';
  const node = {
    tag,
    children: [],
    parent: null,
    dataset: {},
    disabled: false,
    className: '',
    hidden: attrs.has('hidden'),
    get textContent() { return [ownText, ...node.children.map((child) => child.textContent)].join(''); },
    set textContent(value) { node.children = []; ownText = String(value); },
    getAttribute: (name) => (attrs.has(name) ? attrs.get(name) : null),
    setAttribute(name, value = '') { attrs.set(name, String(value)); if (name === 'hidden') node.hidden = true; },
    removeAttribute(name) { attrs.delete(name); if (name === 'hidden') node.hidden = false; },
    hasAttribute: (name) => attrs.has(name),
    attributeNames: () => [...attrs.keys()],
    addEventListener: (type, handler) => listeners.set(type, [...(listeners.get(type) || []), handler]),
    append(...children) {
      children.forEach((child) => {
        if (child.parent) child.remove();
        child.parent = node;
        node.children.push(child);
      });
    },
    replaceChildren(...children) {
      node.children.forEach((child) => { blurIfRemoved(document, child); child.parent = null; });
      node.children = [];
      ownText = '';
      node.append(...children);
    },
    remove() {
      blurIfRemoved(document, node);
      if (node.parent) node.parent.children = node.parent.children.filter((child) => child !== node);
      node.parent = null;
    },
    matches(selector) {
      const { name, value } = parseSelector(selector);
      return attrs.has(name) && (value === undefined || attrs.get(name) === value);
    },
    closest(selector) {
      for (let current = node; current; current = current.parent) {
        if (current.matches?.(selector)) return current;
      }
      return null;
    },
    contains(other) {
      for (let current = other; current; current = current.parent) if (current === node) return true;
      return false;
    },
    find(predicate) {
      for (const child of node.children) {
        if (predicate(child)) return child;
        const found = child.find(predicate);
        if (found) return found;
      }
      return null;
    },
    querySelectorAll(selector) {
      const found = [];
      const walk = (current) => current.children.forEach((child) => {
        if (child.matches(selector)) found.push(child);
        walk(child);
      });
      walk(node);
      return found;
    },
    querySelector(selector) { return node.querySelectorAll(selector)[0] || null; },
    // Like a browser: a disabled control refuses focus (activeElement is
    // unchanged); a real focus change fires a bubbling focusin, seen at the document.
    focus() {
      if (node.disabled || document.activeElement === node) return;
      document.activeElement = node;
      document.dispatchEvent({ type: 'focusin', target: node });
    },
    blur() { if (document.activeElement === node) document.activeElement = document.body; },
    click() {
      const event = { type: 'click', target: node, defaultPrevented: false, preventDefault() { this.defaultPrevented = true; } };
      if (node.disabled) return;
      for (let current = node; current; current = current.parent) {
        (current.listenersFor?.('click') || []).forEach((handler) => handler(event));
      }
      document.dispatchEvent(event);
    },
    listenersFor: (type) => listeners.get(type) || [],
  };
  return node;
}

function visible(node) {
  for (let current = node; current; current = current.parent) if (current.hidden) return false;
  return true;
}

function json(payload, status = 200) {
  return { ok: status >= 200 && status < 300, status, json: async () => payload };
}

const DATABASE = 'ef'.repeat(16);
const OP_NATIVE = '11'.repeat(16);
const OP_LEGACY = '22'.repeat(16);
const OP_HISTORY = '33'.repeat(16);
const STALE = 'the obligations changed since they were presented; review them again';
const nativeItem = (ordinal, path, extra = {}) => ({
  ordinal, effect: 'publish', path, source_path: null, stage: null, state: 'planned', pending: true, staged: false,
  role: null, critical: false, awaiting_scan: false, restorable: false, disposable: false, conditions: [], ...extra,
});
const nativeEntry = (id, extra = {}) => ({
  operation_id: id, label: 'legacy-watermark', origin: 'legacy', phase: 'attention', outcome: null, since: null,
  created_at: 1_764_000_000_000, updated_at: 1_764_000_000_000, other_generation: false, standing: 'active',
  storage: { state: 'not_observed' }, conditions: [], actions: ['check_again'], items: [], continued: false, complete: true,
  ...extra,
});
// Native actions chain several requests; let every pending one finish.
const settled = async () => { for (let i = 0; i < 5; i += 1) await new Promise((resolve) => { setTimeout(resolve, 0); }); };
const settledJob = (result, extra = {}) => ({ state: 'succeeded', refused: false, result, failure: null, ...extra });

// Mirrors processing-recovery-details.njk.
function buildNativePage({ readOnly = false } = {}) {
  const document = makeDocument();
  const el = (tag, attributes, ...children) => {
    const node = makeNode(document, tag, attributes);
    node.append(...children);
    return node;
  };
  const pageEntry = el('div', { 'data-recovery-details-entry': '', hidden: '' },
    el('div', { 'data-recovery-entry-variant': 'gated', hidden: '' }, el('button', { 'data-dialog-open': RECOVERY_DETAILS_DIALOG_ID })),
    el('div', { 'data-recovery-entry-variant': 'unadopted', hidden: '' }, el('button', { 'data-dialog-open': RECOVERY_DETAILS_DIALOG_ID })),
    el('div', { 'data-recovery-entry-variant': 'evidence', hidden: '' }, el('button', { 'data-dialog-open': RECOVERY_DETAILS_DIALOG_ID })));
  const root = el('div', {
    'data-recovery-details': '', 'data-project-id': '7', 'data-csrf': 'csrf-token',
    ...(readOnly ? { 'data-recovery-details-read-only': '' } : {}),
  },
  el('div', { 'data-recovery-details-summary': '' }),
  el('div', { 'data-recovery-details-unadopted': '', hidden: '' }),
  el('div', { 'data-recovery-details-error': '', hidden: '' }, el('p', { 'data-recovery-details-error-text': '' })),
  el('div', { 'data-recovery-details-status': '' }),
  el('button', { 'data-recovery-details-check': '', hidden: '' }),
  el('ul', { 'data-recovery-details-list': '', tabindex: '-1' }),
  el('ul', { 'data-recovery-details-history': '', tabindex: '-1' }),
  el('button', { 'data-recovery-details-more': '', hidden: '' }),
  el('button', { 'data-dialog-close': '' }));
  document.body.append(pageEntry, el('dialog', { id: RECOVERY_DETAILS_DIALOG_ID }, root));
  return { document, root, pageEntry };
}

async function setupNative(entries, { readOnly = false, processingRestricted = false, unadoptedLegacy = null } = {}) {
  const page = buildNativePage({ readOnly });
  const current = { database: DATABASE, entries, processingRestricted, unadoptedLegacy };
  const calls = [];
  const handlers = { obligations: [], post: {}, list: null };
  const fetch = vi.fn(async (url, init = {}) => {
    const method = init.method || 'GET';
    const body = init.body === undefined ? undefined : JSON.parse(init.body);
    calls.push({ method, url, body });
    const [pathname] = url.split('?');
    const base = '/projects/7/assets/processing/recovery';
    if (method === 'GET' && pathname === base) {
      return handlers.list ? handlers.list() : json({ ok: true, ...current, next: null });
    }
    if (method === 'GET' && pathname === `${base}/obligations`) {
      const next = handlers.obligations.shift();
      return typeof next === 'function' ? next() : json(next);
    }
    const action = pathname.slice(base.length + 1);
    if (method === 'POST' && handlers.post[action]) return handlers.post[action](body);
    throw new Error(`Unexpected request ${method} ${url}`);
  });
  const confirm = vi.fn(async () => true);
  const refreshAssets = vi.fn();
  const controller = enhanceProcessingRecoveryDetails(page.document, { fetch, openDialog: () => true, confirm, refreshAssets });
  await settled();
  const controls = () => page.root.querySelectorAll('[data-recovery-control]');
  return {
    ...page, calls, handlers, confirm, controller, current, refreshAssets,
    shown: () => page.pageEntry.children.filter(visible).map((node) => node.getAttribute('data-recovery-entry-variant')),
    control: (key) => controls().find((node) => node.getAttribute('data-recovery-control') === key),
    controlKeys: () => controls().map((node) => node.getAttribute('data-recovery-control')),
    status: () => page.root.querySelector('[data-recovery-details-status]').textContent,
    error: () => page.root.querySelector('[data-recovery-details-error-text]').textContent,
    list: (name) => page.root.querySelector(`[data-recovery-details-${name}]`),
  };
}

describe('Recovery Details', () => {
  it('opening reads records only and offers exactly what the projection lists', async () => {
    const page = await setupNative([
      nativeEntry(OP_NATIVE, {
        origin: 'native', label: 'Watermark', actions: ['check_again', 'keep'],
        items: [nativeItem(0, 'a.png', { state: 'uncertain' })],
      }),
      nativeEntry(OP_HISTORY, { standing: 'resolved', phase: 'settled', outcome: 'legacy_resolved', actions: ['acknowledge'] }),
    ]);
    page.pageEntry.querySelector(`[data-dialog-open="${RECOVERY_DETAILS_DIALOG_ID}"]`).click();
    await settled();
    expect(page.calls.map((call) => call.method)).toEqual(['GET', 'GET']);
    expect(page.controlKeys()).toEqual([`${OP_NATIVE}:keep`, `${OP_HISTORY}:acknowledge`]);
    expect(page.control(`${OP_NATIVE}:keep`).textContent).toBe('Leave files and stop tracking');
    expect(page.list('check').hidden).toBe(false);
    expect(page.list('list').textContent).toContain('Outcome uncertain');
    expect(page.list('history').textContent).toContain('Recovery finished. Nothing here needs your attention.');
    expect(page.pageEntry.getAttribute('data-recovery-state')).toBe('evidence');
  });

  it('offers Rescan affected files exactly where the projection lists it, never from awaiting paths alone', () => {
    const awaiting = nativeEntry(OP_LEGACY, { items: [nativeItem(0, 'a.png', { awaiting_scan: true })] });
    const names = (entry) => presentNativeRecoveryEntry(entry).actions.map((action) => action.name);
    // Archived, another generation or otherwise ineligible: native recovery lists no rescan.
    expect(names(awaiting)).toEqual([]);
    expect(names({ ...awaiting, other_generation: true, actions: ['check_again', 'accept_current_situation'] }))
      .toEqual(['accept_current_situation']);
    expect(names({ ...awaiting, actions: ['check_again', 'rescan', 'accept_current_situation'] }))
      .toEqual(['rescan', 'accept_current_situation']);
    expect(names({ ...awaiting, actions: ['accept_current_files'] })).toEqual(['accept_current_files']);
    expect(presentNativeRecoveryEntry({ ...nativeEntry(OP_LEGACY), actions: ['rescan'] }).actions)
      .toEqual([{ name: 'rescan', label: 'Rescan affected files' }]);
  });

  it('Accept current situation lists every obligation and confirms exactly the reviewed digest', async () => {
    const page = await setupNative([nativeEntry(OP_LEGACY, {
      actions: ['check_again', 'accept_current_situation'], items: [nativeItem(0, 'e.png', { state: 'uncertain' })],
    })]);
    const obligations = [['uncertain', 0, 'e.png'], ['unauthorized', 1, 'f.png'], ['unreconciled', 2, 'g.png']];
    page.handlers.obligations.push({ ok: true, digest: 'a'.repeat(32), obligations });
    page.handlers.post['accept-current-situation'] = () => json({
      ok: true,
      request: settledJob({ status: 'reconciliation' }),
      scan: { project: 'complete', paths: 3, counts: { missing: 3 } },
      settlement: settledJob({ status: 'settled', released: 3, requested: 3, outcome: 'accepted_unresolved' }),
    });
    page.control(`${OP_LEGACY}:accept_current_situation`).click();
    await settled();
    const review = page.root.querySelector(`[data-recovery-review="${OP_LEGACY}"]`);
    expect(review.querySelectorAll('[data-recovery-review]')).toHaveLength(0);
    expect(review.textContent).toContain('e.png');
    expect(review.textContent).toContain('f.png');
    expect(review.textContent).toContain('g.png');
    expect(page.calls.filter((call) => call.method === 'POST')).toEqual([]);
    page.control(`${OP_LEGACY}:confirm`).click();
    await settled();
    const asked = page.confirm.mock.calls[0][1];
    expect(asked.message).toContain('3 listed items');
    expect(asked.message).toContain('Missing or uncertain data is not restored');
    expect(asked.message).toContain('no files are deleted');
    expect(page.calls.filter((call) => call.method === 'POST'))
      .toEqual([{ method: 'POST', url: '/projects/7/assets/processing/recovery/accept-current-situation', body: { database: DATABASE, operationId: OP_LEGACY, obligations: 'a'.repeat(32) } }]);
    expect(page.status()).toContain('Missing or uncertain data was not restored');
  });

  it('accepts a native record of an older generation through the same review and confirmation', async () => {
    const page = await setupNative([nativeEntry(OP_NATIVE, {
      origin: 'native', label: 'Watermark', phase: 'registering', other_generation: true,
      actions: ['check_again', 'accept_current_situation'],
      items: [nativeItem(0, 'p.png', { effect: 'capture', state: 'applied' }), nativeItem(1, 'p.png', { effect: 'replace', state: 'not_applied' }),
        nativeItem(2, 'm.png', { effect: 'move', source_path: 's.png', state: 'applied' })],
    })]);
    expect(page.controlKeys()).toEqual([`${OP_NATIVE}:accept_current_situation`]);
    // A movement's obligations name its destination and its source.
    page.handlers.obligations.push({ ok: true, digest: 'c'.repeat(32), obligations: [['unreconciled', 0, 'p.png'], ['unreconciled', 1, 'p.png'],
      ['unreconciled', 2, 'm.png'], ['unreconciled', 2, 's.png']] });
    page.handlers.post['accept-current-situation'] = () => json({
      ok: true,
      request: settledJob({ status: 'reconciliation' }),
      scan: { project: 'complete', paths: 3, counts: { missing: 3 } },
      settlement: settledJob({ status: 'settled', released: 3, requested: 3, outcome: 'accepted_unresolved' }),
    });
    page.control(`${OP_NATIVE}:accept_current_situation`).click();
    await settled();
    expect(page.calls.find((call) => call.url.includes('/obligations')).url).toContain(`database=${DATABASE}&operation=${OP_NATIVE}&decision=accept`);
    const listed = page.root.querySelector(`[data-recovery-review="${OP_NATIVE}"]`).textContent;
    expect(listed.split('p.png:')).toHaveLength(3);
    expect(listed).toContain('m.png:');
    expect(listed).toContain('s.png:');
    page.control(`${OP_NATIVE}:confirm`).click();
    await settled();
    expect(page.confirm.mock.calls[0][1].message).toContain('4 listed items');
    expect(page.calls.filter((call) => call.method === 'POST'))
      .toEqual([{ method: 'POST', url: '/projects/7/assets/processing/recovery/accept-current-situation', body: { database: DATABASE, operationId: OP_NATIVE, obligations: 'c'.repeat(32) } }]);
  });

  it('a stale confirmation changes nothing, says so, and shows the current list to confirm again', async () => {
    const page = await setupNative([nativeEntry(OP_LEGACY, { actions: ['check_again', 'accept_current_situation'] })]);
    page.handlers.obligations.push(
      { ok: true, digest: 'a'.repeat(32), obligations: [['uncertain', 0, 'e.png'], ['unreconciled', 1, 'g.png']] },
      { ok: true, digest: 'b'.repeat(32), obligations: [['uncertain', 0, 'e.png']] },
    );
    const bodies = [];
    page.handlers.post['accept-current-situation'] = (body) => {
      bodies.push(body);
      return json({
        ok: true,
        request: { state: 'failed', refused: true, result: { status: 'refused', reason: STALE }, failure: `refused: ${STALE}` },
        scan: null,
        settlement: null,
      });
    };
    page.control(`${OP_LEGACY}:accept_current_situation`).click();
    await settled();
    page.control(`${OP_LEGACY}:confirm`).click();
    await settled();
    expect(page.status()).toContain('changed since you reviewed them, so nothing was changed');
    const review = page.root.querySelector(`[data-recovery-review="${OP_LEGACY}"]`);
    expect(review.textContent).toContain('e.png');
    expect(review.textContent).not.toContain('g.png');
    page.control(`${OP_LEGACY}:confirm`).click();
    await settled();
    expect(bodies.map((body) => body.obligations)).toEqual(['a'.repeat(32), 'b'.repeat(32)]);
  });

  it('a rescan that settles only part of the request is not presented as resolved', async () => {
    const page = await setupNative([nativeEntry(OP_LEGACY, {
      actions: ['check_again', 'rescan'],
      items: [nativeItem(0, 'a.png', { awaiting_scan: true }), nativeItem(1, 'b.png', { awaiting_scan: true })],
    })]);
    page.handlers.post.reconcile = (body) => {
      expect(body).toEqual({ database: DATABASE, operationId: OP_LEGACY });
      return json({
        ok: true,
        request: settledJob({ status: 'reconciliation' }),
        scan: { project: 'complete', paths: 2, counts: { reconciled: 1, held: 1 } },
        settlement: settledJob({ status: 'settled', released: 1, requested: 2, outcome: null }),
      });
    };
    page.control(`${OP_LEGACY}:rescan`).click();
    await settled();
    expect(page.status()).toBe('The rescan reconciled 1 of 2 affected items. The rest stay protected and this recovery remains open. Of the rescanned paths, 1 held by another operation.');
    expect(nativeReconciliationMessage('rescan', {
      request: settledJob({ status: 'reconciliation' }),
      scan: { counts: { reconciled: 2 } },
      settlement: { state: 'failed', refused: true, result: { status: 'refused', reason: 'the coverage names a path that was not requested' } },
    })).toMatch(/^The rescan finished, but recovery refused to settle it, so nothing was settled\./);
    expect(nativeReconciliationMessage('accept_current_files', {
      request: settledJob({ status: 'reconciliation' }), scan: { counts: {} },
      settlement: settledJob({ status: 'settled', released: 0, requested: 0, outcome: null }),
    })).toContain('the current files were not accepted and processing stays restricted');
    // Every requested path reconciled while the operation still waits on a decision.
    expect(nativeReconciliationMessage('rescan', {
      request: settledJob({ status: 'reconciliation' }), scan: { counts: { reconciled: 2 } },
      settlement: settledJob({ status: 'settled', released: 2, requested: 2, outcome: null }),
    })).toBe('The rescan reconciled all 2 affected items, but this recovery remains open: what is still listed needs a decision.');
  });

  it('acknowledges resolved history on an archived project, and the notice stays gone after reload', async () => {
    const page = await setupNative([
      nativeEntry(OP_LEGACY, { items: [nativeItem(0, 'a.png', { awaiting_scan: true })] }),
      nativeEntry(OP_HISTORY, { standing: 'resolved', phase: 'settled', outcome: 'kept', actions: ['acknowledge'] }),
    ], { readOnly: true });
    expect(page.controlKeys()).toEqual([`${OP_HISTORY}:acknowledge`]);
    page.handlers.post.acknowledge = (body) => {
      expect(body).toEqual({ database: DATABASE, operationId: OP_HISTORY });
      page.current.entries = page.current.entries.slice(0, 1);
      return json({ ok: true, job: settledJob({ status: 'acknowledged' }) });
    };
    page.control(`${OP_HISTORY}:acknowledge`).focus();
    page.control(`${OP_HISTORY}:acknowledge`).click();
    await settled();
    expect(page.status()).toBe('Notice acknowledged. No files were changed.');
    expect(page.list('history').textContent).toBe('No unacknowledged recovery history.');
    expect(page.document.activeElement).not.toBe(page.document.body);
    await page.controller.opened();
    expect(page.list('history').textContent).toBe('No unacknowledged recovery history.');
  });

  it('an interrupted action stays unknown even when the records cannot be read afterwards', async () => {
    const page = await setupNative([nativeEntry(OP_LEGACY)]);
    page.handlers.post.check = () => json({ ok: false, error: { code: 'RECOVERY_INTERRUPTED' } }, 503);
    page.handlers.list = () => json({ ok: false, error: { code: 'RECOVERY_UNAVAILABLE' } }, 503);
    page.list('check').click();
    await settled();
    expect(page.status()).toBe('');
    expect(page.error()).toContain('what it did is unknown');
    expect(page.error()).not.toMatch(/finished\.|restored\./);
    page.handlers.list = null;
    page.handlers.post.check = () => json({ ok: false, error: { code: 'RECOVERY_BUSY' } }, 503);
    page.list('check').click();
    await settled();
    expect(page.error()).toBe('Recovery is busy right now. Try again shortly.');
  });

  it('Delete recovery copy is confirmed per copy and its result read from the records afterwards', async () => {
    const copies = [
      nativeItem(0, 'a.png', { staged: true, stage: 'aa.0.output', disposable: true }),
      nativeItem(1, 'b.png', { staged: true, stage: 'bb.1.output', disposable: true }),
    ];
    const page = await setupNative([nativeEntry(OP_LEGACY, { actions: ['check_again', 'dispose'], items: copies })]);
    page.handlers.post.dispose = () => json({ ok: true, job: settledJob({ status: 'disposal', conditions: [], conditions_omitted: 0 }) });
    page.confirm.mockResolvedValueOnce(false);
    page.control(`${OP_LEGACY}:dispose:1`).click();
    await settled();
    expect(page.calls.filter((call) => call.method === 'POST')).toEqual([]);
    page.control(`${OP_LEGACY}:dispose:1`).click();
    await settled();
    expect(page.confirm.mock.calls[1][1]).toMatchObject({ destructive: true, confirmLabel: 'Delete recovery copy' });
    expect(page.confirm.mock.calls[1][1].message).toContain('bb.1.output kept for b.png');
    expect(page.calls.filter((call) => call.method === 'POST').map((call) => call.body))
      .toEqual([{ database: DATABASE, operationId: OP_LEGACY, ordinal: 1, path: 'b.png', stage: 'bb.1.output' }]);
    // The records still hold the copy, and the result establishes no cause.
    expect(page.status()).toBe('Recovery copy remains unresolved.');
    // No longer recorded: removed or found already absent, which the result does not distinguish.
    page.current.entries = [nativeEntry(OP_LEGACY, { actions: ['check_again', 'dispose'], items: [{ ...copies[0], staged: false, stage: null, disposable: false }, copies[1]] })];
    page.control(`${OP_LEGACY}:dispose:0`).click();
    await settled();
    expect(page.status()).toBe('Recovery copy is no longer present.');
    expect(page.status()).not.toMatch(/deleted/i);
    // Only an established identity refusal is named as one.
    page.handlers.post.dispose = () => json({ ok: true, job: settledJob({ status: 'disposal', conditions: [['unauthorized', 1]] }) });
    page.control(`${OP_LEGACY}:dispose:1`).click();
    await settled();
    expect(page.status()).toBe('CreatorCrate could not confirm the copy is its own, so it was not removed.');
  });

  it('a native disposal names the retained kind the projection supplies, and none is offered without it', async () => {
    const retained = (ordinal, path, kind) => nativeItem(ordinal, path, {
      effect: 'capture', state: 'applied', staged: true, disposable: true, role: 'original', retained_kind: kind,
    });
    const page = await setupNative([nativeEntry(OP_NATIVE, {
      origin: 'native', label: 'Watermark', actions: ['check_again', 'dispose'],
      items: [retained(0, 'a.png', 'file'), retained(1, 'set', 'directory'), retained(2, 'c.png', null)],
    })]);
    page.handlers.post.dispose = () => json({ ok: true, job: settledJob({ status: 'disposal', conditions: [] }) });
    expect(page.controlKeys().filter((key) => key.includes(':dispose:'))).toEqual([`${OP_NATIVE}:dispose:0`, `${OP_NATIVE}:dispose:1`]);
    page.control(`${OP_NATIVE}:dispose:0`).click();
    await settled();
    page.control(`${OP_NATIVE}:dispose:1`).click();
    await settled();
    expect(page.calls.filter((call) => call.method === 'POST').map((call) => call.body)).toEqual([
      { database: DATABASE, operationId: OP_NATIVE, ordinal: 0, mode: 'file' },
      { database: DATABASE, operationId: OP_NATIVE, ordinal: 1, mode: 'empty_directory' },
    ]);
  });

  it('presents an operation a job still owns as in progress, offering no decision', () => {
    const live = nativeEntry(OP_NATIVE, { origin: 'native', conditions: ['in_progress'], actions: [] });
    const presented = presentNativeRecoveryEntry(live);
    expect(presented).toMatchObject({ section: 'attention', statusLabel: 'In progress', statusTone: 'neutral', actions: [] });
    expect(presentNativeRecoverySummary({ entries: [live, nativeEntry(OP_LEGACY)] }).paragraphs).toEqual([
      '1 recovery record needs attention.',
      '1 record is still in progress; CreatorCrate leaves it alone until it finishes.',
    ]);
    expect(nativeCheckMessage(settledJob({ status: 'checked', native_pass: 'ran', operations: 2, settled: 1, in_progress: 1 })))
      .toBe('Check complete: 2 recovery records checked, 1 resolved. 1 record still in progress was left alone.');
  });

  it('summarizes Check again, archived observation and paged entries as the worker reported them', () => {
    expect(nativeCheckMessage(settledJob({ status: 'checked', native_pass: 'withheld_archived', operations: 2, settled: 1, observed: 2 })))
      .toBe('Check complete: 2 recovery records checked, 1 resolved. This project is archived, so its files were only checked, not changed.');
    expect(nativeCheckMessage({ state: 'cancelled', refused: false, result: null })).toContain('was stopped before it finished');
    // A check that ended early still reports the results it recorded, not completion.
    expect(nativeCheckMessage({
      state: 'failed', refused: false, failure: 'advance refused',
      result: { status: 'checked', native_pass: 'ran', operations: 1, settled: 0, registrations: { delivered: 1, committed: 1 } },
    }, { record: null })).toBe('Check again did not finish. The list shows what it recorded. Results were recorded in the catalogue once before it ended, and that stays recorded.');
    const first = { entries: [nativeEntry(OP_LEGACY, { items: [nativeItem(0, 'a.png')], complete: false })] };
    const merged = mergeNativeRecoveryPage(mergeNativeRecoveryPage([], first), {
      entries: [{ ...nativeEntry(OP_LEGACY, { items: [nativeItem(1, 'b.png')] }), continued: true, actions: [] }],
    });
    expect(merged).toHaveLength(1);
    expect(merged[0].items.map((item) => item.path)).toEqual(['a.png', 'b.png']);
    expect(merged[0].actions).toEqual(['check_again']);
    expect(presentNativeRecoverySummary({ processingRestricted: true, entries: merged }).entryPoint).toBe('gated');
  });

  it('keeps tracking records and worker diagnostics out of the main presentation', () => {
    // Adopted tracking of a published file is recorded `uncertain` only to keep its path protected.
    const tracked = presentNativeRecoveryEntry(nativeEntry(OP_LEGACY, {
      items: [nativeItem(0, 'out.png', { role: 'public_tracking', state: 'uncertain', awaiting_scan: true })],
    }));
    expect([tracked.statusLabel, tracked.items[0].state]).toEqual(['Needs attention', 'awaiting a rescan']);
    expect(presentNativeRecoveryEntry(nativeEntry(OP_LEGACY, { items: [nativeItem(0, 'a.png', { role: 'original', state: 'uncertain' })] }))
      .statusLabel).toBe('Outcome uncertain');
    const conflict = presentNativeRecoveryEntry(nativeEntry(OP_LEGACY, {
      standing: 'conflict',
      conditions: [['residue', 'aa.0.output: not removed']],
      items: [nativeItem(0, 'a.png', { conditions: [['restoration_refused', 'move file x: File exists (os error 17)']] })],
    }));
    // A refused restoration does not establish an occupied destination.
    expect([conflict.statusLabel, conflict.summary]).toEqual(['Restoration refused', 'Original file could not be restored.']);
    expect(conflict.items[0].notes[0]).toBe('Its original could not be restored.');
    expect([conflict.summary, ...conflict.conditions, ...conflict.items[0].notes].join(' ')).not.toMatch(/os error|not removed|occupied|conflict|unchanged|check again/i);
    expect(conflict.technical).toEqual(expect.arrayContaining([
      { label: 'Condition', value: 'residue: aa.0.output: not removed' },
      { label: 'Item 0', value: 'restoration_refused: move file x: File exists (os error 17)' },
    ]));
  });

  it('words a refused category creation\'s due compensation and offers only what the worker lists', () => {
    const due = (actions) => presentNativeRecoveryEntry(nativeEntry(OP_NATIVE, {
      origin: 'native', label: 'category_create', phase: 'cleanup', actions,
      conditions: [['compensation_due', 'directory wm-new: refused registration']],
      items: [nativeItem(0, 'wm-new', { effect: 'create_directory', state: 'applied', conditions: [['compensation_due', 'not yet removed']] })],
    }));
    const offered = due(['check_again', 'keep']);
    expect(offered.conditions).toContain(
      'A folder created by a refused change is due to be removed; Check again removes it only while it is empty.',
    );
    expect(offered.items[0].notes).toContain(
      'Its folder was created by a change that was refused; Check again removes it only if it is still empty.',
    );
    expect(offered.actions.map((action) => action.name)).toEqual(['keep']);
    expect(offered.items[0].disposable).toBe(false);
    // A diagnostic never grants an action the worker did not list.
    expect(due([]).actions).toEqual([]);
    expect(offered.technical).toEqual(expect.arrayContaining([
      { label: 'Condition', value: 'compensation_due: directory wm-new: refused registration' },
    ]));
  });

  it('shows one entry point: a decision that restricts processing, earlier records, records to review, or none', async () => {
    const legacy = { records: 2, files: 3, restrictsProcessing: true, processingActive: false, handingOver: false };
    expect((await setupNative([])).shown()).toEqual([]);
    expect((await setupNative([nativeEntry(OP_LEGACY)])).shown()).toEqual(['evidence']);
    expect((await setupNative([], { unadoptedLegacy: legacy })).shown()).toEqual(['unadopted']);
    expect((await setupNative([nativeEntry(OP_LEGACY)], { unadoptedLegacy: legacy })).shown()).toEqual(['unadopted']);
    expect((await setupNative([], { processingRestricted: true, unadoptedLegacy: legacy })).shown()).toEqual(['gated']);
    const page = await setupNative([]);
    // The Processing dialogs report a possible change: the records are read again.
    page.current.unadoptedLegacy = legacy;
    page.document.dispatchEvent({ type: RECOVERY_DETAILS_SYNC_EVENT });
    await settled();
    expect(page.shown()).toEqual(['unadopted']);
    expect(page.calls.every((call) => call.method === 'GET')).toBe(true);
  });

  it('reports earlier records recovery has not taken over, offers no action on them, and never presents the list as clear', async () => {
    const page = await setupNative([], {
      unadoptedLegacy: { records: 2, files: 3, restrictsProcessing: true, processingActive: false, handingOver: false },
    });
    const text = (name) => page.list(name).children.map((node) => node.textContent);
    expect(page.list('unadopted').hidden).toBe(false);
    expect(text('unadopted')).toEqual([
      '2 earlier recovery records (3 recorded files) have not been taken over by recovery.',
      'CreatorCrate keeps them exactly as they were recorded. No action is available for them here.',
      'Processing of this project stays closed while they remain.',
    ]);
    expect(text('summary')).toEqual(['Earlier recovery records remain that recovery has not taken over. They are described below.']);
    expect(page.list('summary').className).toContain('notice--warning');
    expect(text('list')).toEqual(['No listed record needs a decision.']);
    expect(page.controlKeys()).toEqual([]);
    expect(page.list('check').hidden).toBe(true);

    page.current.unadoptedLegacy = null;
    await page.controller.opened();
    expect(page.list('unadopted').hidden).toBe(true);
    expect(text('summary')).toEqual(['Nothing needs attention and there is no unacknowledged recovery history.']);
    expect(text('list')).toEqual(['Nothing needs attention.']);
    const [counted] = presentUnadoptedLegacy({ unadoptedLegacy: { records: 1, files: 0, restrictsProcessing: false } }).paragraphs;
    expect(counted).toBe('1 earlier recovery record has not been taken over by recovery.');
    expect(presentUnadoptedLegacy({ unadoptedLegacy: null })).toBeNull();
  });

  it('a listing of a database that was replaced changes nothing, and the current records take its place', async () => {
    const page = await setupNative([nativeEntry(OP_HISTORY, { standing: 'settled_automatically', phase: 'settled', outcome: 'resolved', actions: ['acknowledge'] })]);
    const RESTORED = '01'.repeat(16);
    page.handlers.post.acknowledge = (body) => {
      if (body.database !== DATABASE) return json({ ok: true, job: settledJob({ status: 'acknowledged' }) });
      Object.assign(page.current, { database: RESTORED });
      return json({ ok: false, error: { code: 'RECOVERY_DATABASE_CHANGED', message: 'x' } }, 409);
    };
    page.control(`${OP_HISTORY}:acknowledge`).click();
    await settled();
    expect(page.error()).toContain('The database was replaced');
    expect(page.controller.state.view.database).toBe(RESTORED);
    page.control(`${OP_HISTORY}:acknowledge`).click();
    await settled();
    expect(page.status()).toBe('Notice acknowledged. No files were changed.');
    expect(page.calls.filter((call) => call.method === 'POST').map((call) => call.body.database)).toEqual([DATABASE, RESTORED]);
  });

  const REFUSED_DECISIONS = {
    'the review of Keep': { decision: 'keep', review: 'refused' },
    'the review of Accept current situation': { decision: 'accept_current_situation', review: 'refused' },
    'a confirmed Keep': { decision: 'keep', review: 'answered', post: 'keep' },
    'a confirmed Accept current situation': { decision: 'accept_current_situation', review: 'answered', post: 'accept-current-situation' },
    'Keep of a native record': { decision: 'keep', origin: 'native', post: 'keep' },
    Acknowledge: { decision: 'acknowledge', standing: 'resolved', post: 'acknowledge' },
  };
  const REFUSALS = {
    RECOVERY_DATABASE_CHANGED: 'The database was replaced since these records were read, so nothing was changed.',
    RECOVERY_DECISION_UNAVAILABLE: 'This decision is not available for the record as it is now.',
  };
  const CURRENT_LIST = /The list shows (the current records|its current state)\./;

  /** Refuses `refused` with `code`, once `moved` changed what the server lists. */
  async function refusedDecision({ decision, origin = 'legacy', standing = 'active', review = null, post = null }, code, moved) {
    const page = await setupNative([nativeEntry(OP_LEGACY, { label: 'legacy-convert', origin, standing, actions: ['check_again', decision] })]);
    const refuse = () => {
      moved(page);
      return json({ ok: false, error: { code, message: 'x' } }, 409);
    };
    if (post) page.handlers.post[post] = refuse;
    if (review) page.handlers.obligations.push(review === 'refused' ? refuse : { ok: true, digest: 'a'.repeat(32), obligations: [['uncertain', 0, 'a.png']] });
    page.control(`${OP_LEGACY}:${decision}`).focus();
    page.control(`${OP_LEGACY}:${decision}`).click();
    await settled();
    if (review === 'answered') {
      page.control(`${OP_LEGACY}:confirm`).click();
      await settled();
    }
    return page;
  }

  describe.each(Object.entries(REFUSED_DECISIONS))('%s refused because the records moved on', (_name, refused) => {
    it('RECOVERY_DATABASE_CHANGED: the replacing database and its records take the list over, and serve the next action', async () => {
      const RESTORED = '01'.repeat(16);
      const page = await refusedDecision(refused, 'RECOVERY_DATABASE_CHANGED', ({ current }) => {
        Object.assign(current, { database: RESTORED, entries: [nativeEntry(OP_HISTORY, { actions: ['check_again', 'keep'], items: [nativeItem(0, 'restored.png')] })] });
      });
      expect(page.error()).toBe(`${REFUSALS.RECOVERY_DATABASE_CHANGED} The list shows the current records.`);
      expect(page.controller.state).toMatchObject({ review: null, busy: null, loading: false, view: { database: RESTORED } });
      expect(page.controlKeys()).toEqual([`${OP_HISTORY}:keep`]);
      expect(page.list('list').textContent).toContain('restored.png');
      expect(page.list('list').textContent + page.list('history').textContent).not.toContain('Conversion');
      expect(page.document.activeElement).not.toBe(page.document.body);
      page.handlers.obligations.push({ ok: true, digest: 'b'.repeat(32), obligations: [['uncertain', 0, 'restored.png']] });
      page.control(`${OP_HISTORY}:keep`).click();
      await settled();
      expect(page.calls.at(-1).url).toContain(`/obligations?database=${RESTORED}&operation=${OP_HISTORY}&decision=keep`);
      expect(page.error()).toBe('');
    });

    it('RECOVERY_DECISION_UNAVAILABLE: a record settled elsewhere is shown as it is now', async () => {
      const page = await refusedDecision(refused, 'RECOVERY_DECISION_UNAVAILABLE', ({ current }) => {
        Object.assign(current, { entries: [nativeEntry(OP_LEGACY, { standing: 'resolved', phase: 'settled', outcome: 'kept' })] });
      });
      expect(page.error()).toBe(`${REFUSALS.RECOVERY_DECISION_UNAVAILABLE} The list shows its current state.`);
      expect(page.controller.state).toMatchObject({ review: null, view: { database: DATABASE } });
      expect(page.controlKeys()).toEqual([]);
      expect(page.list('list').textContent).toBe('Nothing needs attention.');
      expect(page.list('history').textContent).toContain('Left in place');
    });

    it.each(Object.keys(REFUSALS))('%s: a list that could not be read again is never called current', async (code) => {
      const page = await refusedDecision(refused, code, ({ handlers }) => {
        handlers.list = () => json({ ok: false, error: { code: 'RECOVERY_UNAVAILABLE' } }, 503);
      });
      expect(page.error()).toBe(`${REFUSALS[code]} The list still shows the earlier records. Recovery details could not be loaded.`);
      expect(page.controller.state.view.database).toBe(DATABASE);
      expect(page.list('list').textContent + page.list('history').textContent).toContain('Conversion');
    });
  });

  it('calls the list current only once it was read again', async () => {
    let answer;
    const page = await refusedDecision(REFUSED_DECISIONS['the review of Keep'], 'RECOVERY_DATABASE_CHANGED', ({ handlers }) => {
      handlers.list = () => new Promise((resolve) => { answer = resolve; });
    });
    expect(page.error()).toBe(`${REFUSALS.RECOVERY_DATABASE_CHANGED} The list still shows the earlier records.`);
    answer(json({ ok: true, ...page.current, entries: [], next: null }));
    await settled();
    expect(page.error()).toMatch(CURRENT_LIST);
    expect(page.list('list').textContent).toBe('Nothing needs attention.');
  });

  it('a further page refused because the database was replaced never calls the first one current', async () => {
    const page = await setupNative([]);
    page.handlers.list = () => json({ ok: true, ...page.current, entries: [nativeEntry(OP_LEGACY)], next: { standing: 0 } });
    await page.controller.load();
    page.handlers.list = () => json({ ok: false, error: { code: 'RECOVERY_DATABASE_CHANGED' } }, 409);
    page.list('more').click();
    await settled();
    expect(page.error()).toBe(`${REFUSALS.RECOVERY_DATABASE_CHANGED} The list still shows the earlier records.`);
  });

  it('a review that fails for another reason keeps the list and reads nothing again', async () => {
    const page = await setupNative([nativeEntry(OP_LEGACY, { actions: ['check_again', 'keep'] })]);
    page.handlers.obligations.push(() => json({ ok: false, error: { code: 'RECOVERY_BUSY' } }, 503));
    const before = page.calls.length;
    page.control(`${OP_LEGACY}:keep`).click();
    await settled();
    expect(page.error()).toBe('Recovery is busy right now. Try again shortly.');
    expect(page.calls).toHaveLength(before + 1);
  });

  // Every decision whose job the worker refuses, with a reason as its engine gives it.
  const ENGINE_REASONS = {
    settled: OP_LEGACY + ': only an operation that needs attention can be kept or accepted',
    unavailable: OP_LEGACY + ' item 0: the records do not authorize its disposal now',
    running: OP_LEGACY + ': job 7 is acting on this operation; nothing was done',
  };
  const REFUSED_JOBS = {
    Keep: { control: 'keep', post: 'keep', review: true },
    'Keep of a native record': { control: 'keep', post: 'keep', origin: 'native' },
    'Accept current situation': { control: 'accept_current_situation', post: 'accept-current-situation', review: true, reconciles: true },
    'Accept current files': { control: 'accept_current_files', post: 'reconcile', reconciles: true },
    'Rescan affected files': { control: 'rescan', post: 'reconcile', reconciles: true },
    'Delete recovery copy': { control: 'dispose', key: 'dispose:0', post: 'dispose' },
    Acknowledge: { control: 'acknowledge', post: 'acknowledge', standing: 'resolved' },
  };
  const NO_LONGER_LISTED = 'This record has been updated since and is no longer listed, so this action is no longer needed and changed nothing. The list shows the current records.';
  const ALREADY_RESOLVED = 'This record has already been resolved, so this action is no longer needed and changed nothing. The list shows the current records.';
  const NOT_AVAILABLE = 'This action is not available for the record as it is now, so nothing was changed.';

  /** What the dialog says outside the technical details, which name the operation on purpose. */
  function said(page) {
    const words = (node) => (node.tag === 'details' ? '' : node.children.length === 0 ? node.textContent : node.children.map(words).join(' '));
    return words(page.root);
  }

  /** Runs a decision whose job is refused, once `moved` changed what the server lists. */
  async function refusedJob({ control, key = control, post, origin = 'legacy', standing = 'active', review = false, reconciles = false }, result, moved = () => {}) {
    const page = await setupNative([nativeEntry(OP_LEGACY, {
      label: 'legacy-convert', origin, standing, actions: ['check_again', control],
      items: [nativeItem(0, 'a.png', { staged: true, stage: 'aa.0.output', disposable: true, retained_kind: 'file' })],
    })]);
    page.handlers.post[post] = () => {
      moved(page);
      const job = { state: 'failed', refused: true, result: { status: 'refused', ...result }, failure: `refused: ${result.reason}` };
      return json({ ok: true, ...(reconciles ? { request: job, scan: null, settlement: null } : { job }) });
    };
    if (review) page.handlers.obligations.push({ ok: true, digest: 'a'.repeat(32), obligations: [['uncertain', 0, 'a.png']] });
    page.control(`${OP_LEGACY}:${key}`).click();
    await settled();
    if (review) {
      page.control(`${OP_LEGACY}:confirm`).click();
      await settled();
    }
    return page;
  }

  describe.each(Object.entries(REFUSED_JOBS))('%s, refused by its job', (name, decision) => {
    const once = (page) => expect(page.calls.filter((call) => call.method === 'POST')).toHaveLength(1);
    const plain = (page) => {
      expect(said(page)).not.toMatch(/[0-9a-f]{32}|Reason given|only an operation|do not authorize|acting on this operation|job \d/);
      expect(page.error()).toBe('');
    };

    it('says that the record needs it no longer, once the current list shows why', async () => {
      const acknowledged = name === 'Acknowledge';
      const page = await refusedJob(decision, { reason: ENGINE_REASONS.settled }, ({ current }) => {
        current.entries = acknowledged ? [] : [nativeEntry(OP_LEGACY, { standing: 'resolved', phase: 'settled', outcome: 'legacy_resolved', actions: ['acknowledge'] })];
      });
      expect(page.status()).toBe(acknowledged ? NO_LONGER_LISTED : ALREADY_RESOLVED);
      plain(page);
      once(page);
      expect(page.calls.at(-1)).toMatchObject({ method: 'GET', url: '/projects/7/assets/processing/recovery' });
      expect(page.list('list').textContent).toBe('Nothing needs attention.');
      expect(page.list('history').textContent).toContain(acknowledged ? 'No unacknowledged recovery history.' : 'Recovery finished.');
      expect(page.controller.state.review).toBe(null);
    });

    it('claims no resolution while the current list still holds the record', async () => {
      const page = await refusedJob(decision, { reason: ENGINE_REASONS.unavailable });
      expect(page.status()).toBe(`${NOT_AVAILABLE} The list shows the current records.`);
      plain(page);
      once(page);
    });

    it('says when other recovery work still holds the record', async () => {
      const page = await refusedJob(decision, { reason: ENGINE_REASONS.running, in_progress: { operation_id: OP_LEGACY, job: 7, same_request: false } });
      expect(page.status()).toBe('Other recovery work on this record is still running, so this action changed nothing. Try again when it finishes. The list shows the current records.');
      plain(page);
    });

    it('never calls a list current that could not be read again', async () => {
      const page = await refusedJob(decision, { reason: ENGINE_REASONS.settled }, ({ handlers }) => {
        handlers.list = () => json({ ok: false, error: { code: 'RECOVERY_UNAVAILABLE' } }, 503);
      });
      expect(page.status()).toBe(`${NOT_AVAILABLE} The record may already have been updated or resolved. The list still shows the earlier records.`);
      expect(page.error()).toBe('Recovery is unavailable right now, so the request could not be completed.');
      expect(said(page)).not.toMatch(/[0-9a-f]{32}|Reason given|only an operation|shows the current records/);
      expect(page.list('list').textContent + page.list('history').textContent).toContain('Conversion');
      once(page);
    });
  });

  describe('an action that ended early', () => {
    const failed = { state: 'failed', refused: false, result: null, failure: 'x' };
    const stopped = { ...failed, state: 'cancelled' };
    const rescanned = { request: settledJob({ status: 'reconciliation' }), scan: { counts: {} }, settlement: failed };
    const ENDED = [
      ['a failed Keep', REFUSED_JOBS.Keep, { job: failed }, 'did not finish.'],
      ['a stopped Delete recovery copy', REFUSED_JOBS['Delete recovery copy'], { job: stopped }, 'was stopped before it finished.'],
      ['a failed Acknowledge', REFUSED_JOBS.Acknowledge, { job: failed }, 'did not finish.'],
      ['a failed request of a rescan', REFUSED_JOBS['Rescan affected files'], { request: failed, scan: null, settlement: null }, 'did not finish.'],
      ['a failed settlement', REFUSED_JOBS['Accept current files'], rescanned, 'The rescan finished, but settling it did not complete.'],
      ['a settlement whose answer was lost', REFUSED_JOBS['Rescan affected files'], { ...rescanned, settlement: null }, 'The rescan finished, but settling it did not complete.'],
    ];
    const RECORDED = /The list shows what it recorded\./;
    const EARLIER = /The list still shows the earlier records\./;

    /** Runs `decision`, answered with `answer`, and then lists as `list` does. */
    async function endedEarly({ control, key = control, post, standing = 'active', review = false }, answer, list) {
      const page = await setupNative([nativeEntry(OP_LEGACY, {
        label: 'legacy-convert', origin: 'legacy', standing, actions: ['check_again', control],
        items: [nativeItem(0, 'a.png', { staged: true, stage: 'aa.0.output', disposable: true, retained_kind: 'file' })],
      })]);
      page.handlers.post[post] = () => { page.handlers.list = list; return json({ ok: true, ...answer }); };
      if (review) page.handlers.obligations.push({ ok: true, digest: 'a'.repeat(32), obligations: [['uncertain', 0, 'a.png']] });
      page.control(`${OP_LEGACY}:${key}`).click();
      await settled();
      if (review) {
        page.control(`${OP_LEGACY}:confirm`).click();
        await settled();
      }
      return page;
    }

    it.each(ENDED)('%s says that the list shows what it recorded, once that was read', async (_, decision, answer, says) => {
      const page = await endedEarly(decision, answer, null);
      expect(page.status()).toContain(says);
      expect(page.status()).toMatch(RECORDED);
      expect(page.status()).not.toMatch(EARLIER);
    });

    it.each(ENDED)('%s says that the list is the earlier one where it could not be read', async (_, decision, answer, says) => {
      const page = await endedEarly(decision, answer, () => json({ ok: false, error: { code: 'RECOVERY_UNAVAILABLE' } }, 503));
      expect(page.status()).toContain(says);
      expect(page.status()).toMatch(EARLIER);
      expect(page.status()).not.toMatch(RECORDED);
      expect(page.error()).toBe('Recovery is unavailable right now, so the request could not be completed.');
    });

    it('a confirmation that was outdated announces an updated list only once there is one', () => {
      const stale = { code: 'RECOVERY_CONFIRMATION_STALE' };
      expect(nativeRecoveryErrorMessage(stale)).toMatch(/The updated list is shown below/);
      expect(nativeRecoveryErrorMessage(stale, undefined, { listRead: false })).toMatch(EARLIER);
      expect(nativeRecoveryErrorMessage(stale, undefined, { listRead: false })).not.toMatch(/updated list/);
    });
  });

  it('a refusal calls the list current only once it was read again', async () => {
    let answer;
    const page = await refusedJob(REFUSED_JOBS.Keep, { reason: ENGINE_REASONS.settled }, ({ handlers }) => {
      handlers.list = () => new Promise((resolve) => { answer = resolve; });
    });
    expect(page.status()).toContain('The list still shows the earlier records.');
    answer(json({ ok: true, ...page.current, entries: [nativeEntry(OP_LEGACY, { standing: 'settled_automatically', phase: 'settled', outcome: 'legacy_resolved' })], next: null }));
    await settled();
    expect(page.status()).toBe(ALREADY_RESOLVED);
  });

  it('a record beyond the first page is not taken for resolved', () => {
    const view = { entries: [nativeEntry(OP_NATIVE)], next: { section: 'active' } };
    expect(nativeRecoveryRecordStanding(view, OP_LEGACY)).toBe(null);
    expect(nativeRecoveryRecordStanding({ ...view, next: null }, OP_LEGACY)).toBe('unlisted');
    expect(nativeRecoveryRecordStanding(view, OP_NATIVE)).toBe('open');
    const job = { state: 'failed', refused: true, result: { status: 'refused', reason: ENGINE_REASONS.settled } };
    expect(nativeDecisionMessage('keep', job, { record: null })).toBe(`${NOT_AVAILABLE} The list shows the current records.`);
  });

  it('a stale confirmation whose list could not be read again promises no updated list', async () => {
    const page = await refusedJob(REFUSED_JOBS.Keep, { reason: STALE }, ({ handlers }) => {
      handlers.list = () => json({ ok: false, error: { code: 'RECOVERY_UNAVAILABLE' } }, 503);
      handlers.obligations.push(() => json({ ok: false, error: { code: 'RECOVERY_UNAVAILABLE' } }, 503));
    });
    expect(page.status()).toBe('The affected items changed since you reviewed them, so nothing was changed. The list still shows the earlier records.');
  });

  it('a refused settlement, check or archived project is worded without the worker\'s reason', () => {
    const refused = (reason) => ({ state: 'failed', refused: true, result: { status: 'refused', reason } });
    const outcome = { request: settledJob({ status: 'reconciliation' }), scan: { counts: {} }, settlement: refused(ENGINE_REASONS.settled) };
    const start = 'The rescan finished, but recovery refused to settle it, so nothing was settled.';
    for (const action of ['rescan', 'accept_current_files', 'accept_current_situation']) {
      expect(nativeReconciliationMessage(action, outcome, { record: 'open' })).toBe(`${start} The list shows the current records.`);
      expect(nativeReconciliationMessage(action, outcome, { record: 'settled' })).toBe(`${start} This record has already been resolved. The list shows the current records.`);
      expect(nativeReconciliationMessage(action, outcome)).toBe(`${start} The list still shows the earlier records.`);
    }
    expect(nativeCheckMessage(refused(ENGINE_REASONS.running), { record: 'unlisted' }))
      .toBe('Recovery could not carry out this check, so nothing was changed. The list shows the current records.');
    expect(nativeDecisionMessage('keep', refused(`${OP_LEGACY}: scans are withheld while the project is archived`), { record: 'open' }))
      .toBe('This project is archived, so its files cannot be changed or rescanned. Nothing was changed.');
  });

  it('says that recovery is retried automatically, and only where it is', async () => {
    const AUTOMATIC = /automatically|by itself/;
    const waiting = nativeEntry(OP_LEGACY, { items: [nativeItem(0, 'a.png', { restorable: true })] });
    const summary = (entry, options) => presentNativeRecoveryEntry(entry, options).summary;
    expect(summary(waiting)).toBe('Recovery of this processing has not finished. CreatorCrate automatically retries what it can safely continue, such as when storage returns; Check again tries immediately. Decisions are left to you.');
    expect(summary({ ...waiting, standing: 'unavailable' })).toMatch(/so nothing about them was concluded\. CreatorCrate automatically tries again when the storage returns; Check again tries immediately\.$/);
    expect(presentNativeRecoveryEntry(waiting).items[0].notes)
      .toContain('CreatorCrate tries to put the original back by itself; Check again tries immediately.');
    // Neither an archived project nor a record of a replaced database is resumed.
    for (const standing of ['active', 'unavailable']) {
      expect(summary({ ...waiting, standing }, { readOnly: true })).not.toMatch(AUTOMATIC);
      expect(summary({ ...waiting, standing, other_generation: true })).not.toMatch(AUTOMATIC);
    }
    // A contradiction or a decision is never said to resolve by itself.
    for (const undecided of [
      { standing: 'conflict' }, { actions: ['accept_current_files'] }, { conditions: [['private_data_missing']] },
      { items: [nativeItem(0, 'a.png', { state: 'uncertain' })] },
    ]) expect(summary(nativeEntry(OP_LEGACY, undecided))).not.toMatch(AUTOMATIC);
    const archived = await setupNative([waiting], { readOnly: true });
    expect(archived.list('list').querySelector('[data-recovery-entry-summary]').textContent).not.toMatch(AUTOMATIC);
  });

  it('refreshes the asset list after a rescan ran, and only then', async () => {
    const page = await setupNative([nativeEntry(OP_LEGACY, { actions: ['check_again', 'rescan'] })]);
    const outcome = (scan) => json({ ok: true, request: settledJob({ status: 'reconciliation' }), scan, settlement: scan ? settledJob({ status: 'settled', released: 1, requested: 1, outcome: null }) : null });
    page.handlers.post.reconcile = () => outcome(null);
    page.control(`${OP_LEGACY}:rescan`).click();
    await settled();
    expect(page.refreshAssets).not.toHaveBeenCalled();
    page.handlers.post.reconcile = () => outcome({ project: 'complete', paths: 1, counts: { reconciled: 1 } });
    page.control(`${OP_LEGACY}:rescan`).click();
    await settled();
    expect(page.refreshAssets).toHaveBeenCalledTimes(1);
  });
});
