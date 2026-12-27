// Settings Backups: verifies one Backup without leaving the page, and keeps the
// list current while any Backup is being verified. The server renders every
// status. Until it has answered this page's own request, the row shows the
// Verifying status it rendered for that; how a verification ended is only ever
// shown from the list asked for again, so a row never shows a result of this
// script's making.
const SECTION_SELECTOR = '[data-backups-results]';
const NOTICE_SELECTOR = '[data-backup-verification-notice]';
const STATUS_SELECTOR = '[data-backup-verification-status]';
const VERIFYING_SELECTOR = 'template[data-backup-verifying-status]';
const FORM_SELECTOR = 'form[data-backup-verify-form]';
const VERIFYING_REFRESH_MS = 3_000;
const NOTICE_VARIANTS = new Set(['success', 'warning', 'error']);
const NO_ANSWER = {
  variant: 'warning',
  text: 'The verification result could not be confirmed. Check the list below before trying again.',
};
const SESSION_REFUSED = {
  variant: 'error',
  text: 'The backup was not verified because the session expired. Reload the page, then try again.',
};
const controllers = new WeakMap();

const sectionOf = (state) => state.document.querySelector(SECTION_SELECTOR);
const buttonsOf = (state) => [...(sectionOf(state)?.querySelectorAll(`${FORM_SELECTOR} button`) ?? [])];

function showNotice(state, notice) {
  const region = state.document.querySelector(NOTICE_SELECTOR);
  if (!region) return;
  region.className = notice ? `notice notice--${notice.variant}` : '';
  region.hidden = !notice;
  const paragraph = state.document.createElement('p');
  paragraph.textContent = notice?.text ?? '';
  region.replaceChildren(...(notice ? [paragraph] : []));
}

function schedule(state) {
  if (state.timer !== null) state.window.clearTimeout(state.timer);
  state.timer = null;
  if (state.stopped || state.pending || !(Number(sectionOf(state)?.dataset.backupsVerifying) > 0)) return;
  state.timer = state.window.setTimeout(() => {
    state.timer = null;
    refresh(state).finally(() => schedule(state));
  }, VERIFYING_REFRESH_MS);
}

// The list as the server shows it now, in place of the one shown; false when
// it could not be had, which leaves what is shown as it is.
async function refresh(state) {
  const request = ++state.latest;
  try {
    const url = new URL(state.document.location.href);
    url.searchParams.delete('notice');
    const response = await globalThis.fetch(url, { headers: { Accept: 'text/html' }, credentials: 'same-origin' });
    if (!response.ok) return false;
    const page = new state.window.DOMParser().parseFromString(await response.text(), 'text/html');
    const [current, next] = [sectionOf(state), page.querySelector(SECTION_SELECTOR)];
    if (!current || !next || state.stopped || request !== state.latest) return false;
    const focused = current.contains(state.document.activeElement)
      ? state.document.activeElement.closest('[data-backup-filename]')?.dataset.backupFilename : null;
    current.replaceWith(next);
    if (focused) focusRow(state, focused);
    return true;
  } catch {
    return false;
  }
}

function rowOf(state, filename) {
  return [...(sectionOf(state)?.querySelectorAll('[data-backup-filename]') ?? [])]
    .find((row) => row.dataset.backupFilename === filename);
}

function focusRow(state, filename) {
  rowOf(state, filename)?.querySelector(`${FORM_SELECTOR} button:not(:disabled)`)?.focus();
}

// Shows the Verifying status in `row` instead of its earlier one, with that
// one's time. Returns what puts the earlier one back.
function showVerifying(state, row) {
  const cell = row?.querySelector(STATUS_SELECTOR);
  const verifying = state.document.querySelector(VERIFYING_SELECTOR);
  if (!cell || !verifying) return () => {};
  const earlier = [...cell.childNodes];
  cell.replaceChildren(verifying.content.cloneNode(true));
  return () => cell.replaceChildren(...earlier);
}

async function submit(form) {
  try {
    const response = await globalThis.fetch(form.action, {
      method: 'POST',
      body: new globalThis.URLSearchParams(new globalThis.FormData(form)),
      headers: { Accept: 'application/json', 'Content-Type': 'application/x-www-form-urlencoded;charset=UTF-8' },
      credentials: 'same-origin',
    });
    if (response.status === 401 || response.status === 403) return SESSION_REFUSED;
    const { notice } = await response.json();
    return NOTICE_VARIANTS.has(notice?.variant) && typeof notice.text === 'string' ? notice : NO_ANSWER;
  } catch {
    return NO_ANSWER;
  }
}

async function verify(state, form) {
  if (state.pending) return;
  state.pending = true;
  schedule(state);
  // An answer still on its way describes the list before this verification.
  state.latest += 1;
  const row = form.closest('[data-backup-filename]');
  const filename = row?.dataset.backupFilename ?? '';
  const button = form.querySelector('button');
  const label = button?.textContent;
  showNotice(state, null);
  for (const each of buttonsOf(state)) each.disabled = true;
  if (button) button.textContent = 'Verifying…';
  const restoreStatus = showVerifying(state, row);
  const notice = await submit(form);
  state.pending = false;
  if (!await refresh(state)) {
    restoreStatus();
    for (const each of buttonsOf(state)) each.disabled = false;
    if (button) button.textContent = label;
  }
  if (!state.stopped) {
    showNotice(state, notice);
    focusRow(state, filename);
  }
  schedule(state);
}

export function enhanceBackupVerification(document = globalThis.document) {
  if (controllers.has(document) || !document?.querySelector?.(SECTION_SELECTOR)) return;
  const window = document.defaultView || globalThis;
  const state = { document, window, timer: null, latest: 0, pending: false, stopped: false };
  controllers.set(document, state);
  document.addEventListener('submit', (event) => {
    if (!event.target?.matches?.(FORM_SELECTOR)) return;
    event.preventDefault();
    verify(state, event.target);
  });
  window.addEventListener('pagehide', () => {
    state.stopped = true;
    schedule(state);
  });
  window.addEventListener('pageshow', () => {
    state.stopped = false;
    schedule(state);
  });
  schedule(state);
}
