/**
 * The Settings Backups verification client: what it submits, that every status
 * it shows comes from the server's own list, and that nothing is claimed when
 * an answer or the list could not be had. Uses a purpose-built DOM shim (no
 * jsdom dependency in this project).
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { enhanceBackupVerification } from '../src/static/client/settings-backup-verification.js';

const NAME = 'creatorcrate-2026-01-01T000000Z.sqlite';

function makeButton() {
  return { textContent: 'Verify', disabled: false, focused: 0, focus() { this.focused += 1; } };
}

function makeSection({ verifying = 0, status = 'Not verified', time = null } = {}) {
  const button = makeButton();
  const cell = {
    childNodes: [status, time].filter(Boolean).map((textContent) => ({ textContent })),
    replaceChildren(...children) { this.childNodes = children; },
  };
  const row = {
    dataset: { backupFilename: NAME },
    get status() { return cell.childNodes.map((node) => node.textContent).join(' '); },
    querySelector: (selector) => {
      if (selector === '[data-backup-verification-status]') return cell;
      return button.disabled ? null : button;
    },
  };
  const form = {
    action: `/settings/backups/${NAME}/verify`,
    matches: (selector) => selector === 'form[data-backup-verify-form]',
    closest: () => row,
    querySelector: () => button,
  };
  return {
    dataset: { backupsVerifying: String(verifying) },
    row,
    form,
    button,
    contains: () => false,
    querySelectorAll: (selector) => (selector === '[data-backup-filename]' ? [row] : [button]),
  };
}

describe('Settings Backups verification client', () => {
  let state;
  let listeners;
  let pages;
  let answers;
  let requests;

  function mount(section, search = '') {
    listeners = {};
    const region = { className: '', hidden: true, children: [], replaceChildren(...children) { this.children = children; } };
    const window = {
      DOMParser: class { parseFromString(page) { return { querySelector: () => page }; } },
      setTimeout: (...args) => setTimeout(...args),
      clearTimeout: (timer) => clearTimeout(timer),
      addEventListener: (type, handler) => { listeners[type] = handler; },
    };
    state = { section, region };
    const verifying = { content: { cloneNode: () => ({ textContent: 'Verifying' }) } };
    const document = {
      defaultView: window,
      activeElement: null,
      location: { href: `http://localhost/settings/backups${search}` },
      createElement: () => ({ textContent: '' }),
      addEventListener: (type, handler) => { listeners[type] = handler; },
      querySelector: (selector) => {
        if (selector === '[data-backups-results]') return state.section;
        return selector === 'template[data-backup-verifying-status]' ? verifying : region;
      },
    };
    const own = (made) => Object.assign(made, { replaceWith(next) { state.section = own(next); } });
    own(section);
    enhanceBackupVerification(document);
    return document;
  }

  const submit = (form = state.section.form) => {
    const event = { target: form, preventDefault: vi.fn() };
    listeners.submit(event);
    return event;
  };
  const settle = () => vi.advanceTimersByTimeAsync(0);
  const notice = () => state.region.children[0]?.textContent ?? null;

  beforeEach(() => {
    vi.useFakeTimers();
    pages = [];
    answers = [];
    requests = [];
    vi.stubGlobal('FormData', class { constructor() { return new URLSearchParams({ _csrf: 'token' }); } });
    vi.stubGlobal('fetch', vi.fn(async (url, options = {}) => {
      requests.push({ url: String(url), method: options.method ?? 'GET', options });
      const answer = (options.method === 'POST' ? answers : pages).shift();
      if (answer instanceof Promise) return answer;
      if (!answer) throw new TypeError('Failed to fetch');
      return answer;
    }));
  });
  afterEach(() => {
    vi.unstubAllGlobals();
    vi.useRealTimers();
  });

  const page = (options) => ({ ok: true, status: 200, text: async () => makeSection(options) });
  const answer = (status, body) => ({ ok: status === 200, status, json: async () => body });

  it('submits the form with its CSRF token and shows the server\'s own list and notice', async () => {
    mount(makeSection(), '?after=x&after_ms=1&notice=backup_created');
    let arrived;
    answers.push(new Promise((resolve) => { arrived = resolve; }));
    pages.push(page({ status: 'Verified' }));
    const { button } = state.section;
    expect(submit().preventDefault).toHaveBeenCalled();
    await settle();
    expect([button.disabled, button.textContent]).toEqual([true, 'Verifying…']);
    // A second submission while one runs is not sent.
    submit();
    await settle();
    expect(requests).toHaveLength(1);
    expect(requests[0]).toMatchObject({ url: `/settings/backups/${NAME}/verify`, method: 'POST' });
    expect(requests[0].options.body.get('_csrf')).toBe('token');
    expect(requests[0].options.headers.Accept).toBe('application/json');

    arrived(answer(200, { status: 'verified', notice: { variant: 'success', text: 'Backup verified.' } }));
    await settle();
    // The page shown is asked for again, without the notice it was opened with.
    expect(requests[1].url).toBe('http://localhost/settings/backups?after=x&after_ms=1');
    expect(state.section.row.status).toBe('Verified');
    expect([state.region.className, state.region.hidden, notice()]).toEqual(['notice notice--success', false, 'Backup verified.']);
    expect(state.section.button.focused).toBe(1);
  });

  it('shows the row as Verifying, without its earlier time, from the click until the server\'s list arrives', async () => {
    mount(makeSection({ status: 'Verified', time: 'Checked earlier' }));
    const { row } = state.section;
    let arrived;
    let listed;
    answers.push(new Promise((resolve) => { arrived = resolve; }));
    pages.push(new Promise((resolve) => { listed = resolve; }));
    submit();
    expect(row.status).toBe('Verifying');
    await vi.advanceTimersByTimeAsync(20_000);
    expect(row.status).toBe('Verifying');
    arrived(answer(200, { status: 'failed', notice: { variant: 'error', text: 'Verification failed.' } }));
    await settle();
    // How it ended is taken from the list only.
    expect([state.section.row, row.status]).toEqual([row, 'Verifying']);
    listed(page({ status: 'Failed', time: 'Checked now' }));
    await settle();
    expect(state.section.row).not.toBe(row);
    expect(state.section.row.status).toBe('Failed Checked now');
    expect(notice()).toBe('Verification failed.');
  });

  it('leaves no row Verifying that was refused as busy', async () => {
    mount(makeSection({ status: 'Verified', time: 'Checked earlier' }));
    const busy = () => answer(409, { status: 'busy', notice: { variant: 'warning', text: 'Another is running.' } });
    // The list could not be had: what the row showed before is shown again.
    answers.push(busy());
    submit();
    expect(state.section.row.status).toBe('Verifying');
    await settle();
    expect(state.section.row.status).toBe('Verified Checked earlier');
    expect([state.section.button.disabled, notice()]).toEqual([false, 'Another is running.']);

    answers.push(busy());
    pages.push(page({ verifying: 1, status: 'Not verified' }));
    submit();
    await settle();
    expect(state.section.row.status).toBe('Not verified');
    expect([state.section.button.disabled, state.section.button.textContent]).toEqual([false, 'Verify']);
  });

  it('claims nothing when the answer or the list could not be had, and stays usable', async () => {
    mount(makeSection());
    for (const [given, text] of [
      [undefined, /could not be confirmed/],
      [answer(200, { status: 'verified' }), /could not be confirmed/],
      [answer(200, { notice: { variant: 'unexpected', text: 'x' } }), /could not be confirmed/],
      [answer(403, {}), /session expired/],
      [answer(401, {}), /session expired/],
      [answer(409, { notice: { variant: 'warning', text: 'Another is running.' } }), /Another is running/],
    ]) {
      answers.length = 0;
      if (given) answers.push(given);
      submit();
      await settle();
      expect(notice()).toMatch(text);
      expect(state.section.row.status).toBe('Not verified');
      expect([state.section.button.disabled, state.section.button.textContent]).toEqual([false, 'Verify']);
    }
  });

  it('follows a verification running elsewhere until it ends, and only while the page is shown', async () => {
    mount(makeSection({ verifying: 1, status: 'Verifying' }));
    pages.push(page({ verifying: 1, status: 'Verifying' }), page({ status: 'Verified' }));
    await vi.advanceTimersByTimeAsync(2_999);
    expect(requests).toHaveLength(0);
    listeners.pagehide();
    await vi.advanceTimersByTimeAsync(10_000);
    expect(requests).toHaveLength(0);
    listeners.pageshow();
    await vi.advanceTimersByTimeAsync(3_000);
    expect(state.section.row.status).toBe('Verifying');
    await vi.advanceTimersByTimeAsync(3_000);
    expect(state.section.row.status).toBe('Verified');
    await vi.advanceTimersByTimeAsync(30_000);
    expect(requests).toHaveLength(2);
    expect(notice()).toBe(null);
  });

  it('leaves every other form and page alone', async () => {
    mount(makeSection());
    const other = submit({ matches: () => false });
    expect(other.preventDefault).not.toHaveBeenCalled();
    const document = { querySelector: () => null, addEventListener: vi.fn() };
    enhanceBackupVerification(document);
    expect(document.addEventListener).not.toHaveBeenCalled();
  });
});
