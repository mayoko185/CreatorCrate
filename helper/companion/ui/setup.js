// Used directly because `withGlobalTauri` would also add its API to CreatorCrate's pages.
const { invoke } = window.__TAURI_INTERNALS__;

const element = (id) => document.getElementById(id);
const form = element('setup');
const input = element('url');
const status = element('status');
const resetDialog = element('reset-dialog');
const resetButton = element('reset-app');
const resetError = element('reset-error');
const views = {
  setup: [form],
  // Companion Settings belongs to recovery, because CreatorCrate can't show it then.
  recovery: [element('recovery'), element('companion')],
  resetting: [element('resetting')],
  unfinished: [element('unfinished')],
};

let state = {};
// The state on screen, so that hearing of it twice doesn't move the focus again.
let shown = '';
let busy = false;
let linkFailure = null;
let dismissedLinkFailure = 0;

function show(name) {
  shown = '';
  for (const section of Object.values(views).flat()) section.hidden = !views[name].includes(section);
}

const visible = (name) => !views[name][0].hidden;

function setStatus(text, { invalid = false } = {}) {
  status.textContent = text;
  status.classList.toggle('error', invalid);
  if (invalid) input.setAttribute('aria-invalid', 'true');
  else input.removeAttribute('aria-invalid');
}

// Buttons stay focusable while busy; disabling the focused one would drop keyboard focus.
function setBusy(value) {
  busy = value;
  for (const button of document.querySelectorAll('button')) {
    button.setAttribute('aria-disabled', String(value));
  }
  input.readOnly = value;
}

function showForm() {
  show('setup');
  setStatus('');
  element('notice').hidden = !state.configUnusable;
  input.value = state.installUrl ?? '';
  input.focus();
  input.select();
}

function showFailure({ title, message }) {
  show('recovery');
  setStatus('');
  resetError.textContent = '';
  element('failure-title').textContent = title;
  element('failure-message').textContent = message;
  element('install-url').textContent = state.installUrl;
  element('version').textContent = state.version;
  element('retry').focus();
}

function showResetting() {
  show('resetting');
  setStatus('Resetting Companion…');
  element('resetting-title').focus();
}

function showUnfinished(leftovers) {
  show('unfinished');
  setStatus('');
  const intro = document.createElement('p');
  intro.textContent = 'The reset isn’t finished. Companion couldn’t remove:';
  const list = document.createElement('ul');
  for (const { text, path } of leftovers) {
    const item = document.createElement('li');
    item.textContent = path ? `${text}: ${path}` : text;
    list.append(item);
  }
  element('unfinished-details').replaceChildren(intro, list);
  // Each hint only if it can help.
  element('unfinished-login').hidden = !leftovers.some(({ savedLogin }) => savedLogin);
  element('unfinished-files').hidden = leftovers.every(({ savedLogin }) => savedLogin);
  element('retry-reset').focus();
}

/** Shows why an Open locally link didn't work, next to whatever the user is doing. */
function showLinkFailure(failure) {
  if (failure?.id === linkFailure?.id) return;
  linkFailure = failure;
  const banner = element('link-failure');
  banner.hidden = !failure || failure.id === dismissedLinkFailure;
  if (banner.hidden) return;
  const title = document.createElement('p');
  const strong = document.createElement('strong');
  strong.textContent = 'Open locally didn’t work';
  title.append(strong);
  const text = document.createElement('p');
  text.textContent = failure.message;
  // New elements, so that the same text is read out again.
  element('link-failure-text').replaceChildren(title, text);
}

async function refresh() {
  const { linkFailure: failure, ...next } = await invoke('get_setup_state');
  showLinkFailure(failure);
  const key = JSON.stringify(next);
  if (key === shown) return;
  state = next;
  setBusy(next.resetting);
  if (next.resetting) showResetting();
  else if (next.resetLeftovers) showUnfinished(next.resetLeftovers);
  else if (next.failure) showFailure(next.failure);
  else showForm();
  shown = key;
}

async function connect(command, args) {
  if (busy) return;
  shown = '';
  setBusy(true);
  setStatus('Connecting to CreatorCrate…');
  try {
    const { failure } = await invoke(command, args);
    // On success Companion replaces this window with CreatorCrate.
    if (failure) await refresh();
  } catch (error) {
    setBusy(false);
    setStatus(error?.message ?? 'Something went wrong. Try again.', { invalid: Boolean(error?.invalid) });
    if (error?.invalid) input.focus();
  }
}

async function reset() {
  if (busy) return;
  setBusy(true);
  showResetting();
  try {
    await invoke('reset_app');
    await refresh();
  } catch (error) {
    // Nothing has changed.
    await refresh();
    resetError.textContent = error?.message ?? 'Something went wrong. Try again.';
    resetButton.focus();
  }
}

function closeResetDialog() {
  resetDialog.close();
  resetButton.focus();
}

form.addEventListener('submit', (event) => {
  event.preventDefault();
  connect('save_install_url', { url: input.value });
});
input.addEventListener('input', () => {
  if (input.hasAttribute('aria-invalid')) setStatus('');
});
element('retry').addEventListener('click', () => connect('retry_connection'));
element('change').addEventListener('click', () => {
  if (!busy) showForm();
});

resetButton.addEventListener('click', () => {
  if (!busy) resetDialog.showModal();
});
element('reset-cancel').addEventListener('click', closeResetDialog);
element('reset-confirm').addEventListener('click', () => {
  closeResetDialog();
  reset();
});
// It has been confirmed already.
element('retry-reset').addEventListener('click', reset);
resetDialog.addEventListener('cancel', (event) => {
  event.preventDefault();
  closeResetDialog();
});
resetDialog.addEventListener('keydown', (event) => {
  if (event.key !== 'Tab') return;
  event.preventDefault();
  const cancel = element('reset-cancel');
  (document.activeElement === cancel ? element('reset-confirm') : cancel).focus();
});

let beforeDismiss = null;
element('link-failure').addEventListener('focusin', ({ relatedTarget }) => {
  beforeDismiss = relatedTarget;
});
element('link-failure-dismiss').addEventListener('click', () => {
  dismissedLinkFailure = linkFailure.id;
  element('link-failure').hidden = true;
  beforeDismiss?.focus();
});

// Sent by Companion.
window.addEventListener('companion:link-failed', () => {
  // Rendering the rest again would discard what the user has typed.
  invoke('get_setup_state').then((next) => showLinkFailure(next.linkFailure)).catch(() => {});
});
window.addEventListener('companion:changed', () => {
  refresh().catch(() => {});
});
window.addEventListener('companion:settings', () => {
  if (busy || resetDialog.open || !visible('recovery')) return;
  element('companion').scrollIntoView({ block: 'start' });
  resetButton.focus({ preventScroll: true });
  resetButton.scrollIntoView({ block: 'nearest' });
});

try {
  await refresh();
} catch {
  showForm();
}
