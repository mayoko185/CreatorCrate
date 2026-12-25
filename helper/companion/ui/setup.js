// Used directly because `withGlobalTauri` would also add its API to CreatorCrate's pages.
const { invoke } = window.__TAURI_INTERNALS__;

const element = (id) => document.getElementById(id);
const form = element('setup');
const input = element('url');
const status = element('status');
const resetButton = element('reset-app');
const resetError = element('reset-error');
const linksSection = element('browser-links');
const linksRefresh = element('links-refresh');
const linksStatus = element('links-status');
const views = {
  // On the first launch also Companion Settings, but only if there is something to reset.
  setup: [form, linksSection],
  // Companion Settings belongs to recovery, because CreatorCrate can't show it then.
  recovery: [element('recovery'), linksSection, element('companion')],
  resetting: [element('resetting')],
  unfinished: [element('unfinished')],
};
/** What the header says about each of them. */
const headerTitles = {
  setup: 'Companion – Setup',
  recovery: 'Companion – Offline recovery',
  resetting: 'Companion – Resetting',
  unfinished: 'Companion – Reset incomplete',
};

let state = {};
// The state on screen, so that hearing of it twice doesn't move the focus again.
let shown = '';
let busy = false;
let resettable = false;
let linkFailure = null;
let dismissedLinkFailure = 0;

function show(name) {
  shown = '';
  for (const section of Object.values(views).flat()) section.hidden = !views[name].includes(section);
  element('header-title').textContent = headerTitles[name];
  if (linkDialog.open) linkDialog.close();
  if (!linksSection.hidden) readLinks({ renew: true });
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
  // The window can always be closed, and Browser links have nothing to do with the server.
  const independent = '.app-dialog-header *, #browser-links *, #link-dialog *';
  for (const button of document.querySelectorAll(`button:not(${independent})`)) {
    button.setAttribute('aria-disabled', String(value));
  }
  input.readOnly = value;
}

/**
 * Before setup there is no address yet, and nobody could be signed in on a server. So the page has
 * some texts twice, with and without an install URL.
 */
function fillSettings() {
  resetError.textContent = '';
  element('install-url').textContent = state.installUrl ?? '';
  element('version').textContent = state.version;
  const current = state.installUrl ? 'set' : 'none';
  for (const text of document.querySelectorAll('[data-install-url]')) {
    text.hidden = text.dataset.installUrl !== current;
  }
}

/** Shows or hides the reset below the form, and leaves everything else as it is. */
function offerReset() {
  if (!visible('setup')) return;
  const section = element('companion');
  const hadFocus = section.contains(document.activeElement);
  section.hidden = !resettable;
  if (hadFocus && section.hidden) input.focus();
}

function showForm() {
  show('setup');
  setStatus('');
  fillSettings();
  offerReset();
  element('notice').hidden = !state.configUnusable;
  input.value = state.installUrl ?? '';
  input.focus();
  input.select();
}

function showFailure({ title, message }) {
  show('recovery');
  setStatus('');
  fillSettings();
  element('failure-title').textContent = title;
  element('failure-message').textContent = message;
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

// ---- Browser links

// The same as in `settings_entry.js`, which runs in CreatorCrate's pages.
//
// Badge, its color, what it means, the button and what the user has to confirm. `links` is
// what the links are called.
const createHandlers = (links) => ({
  __proto__: null,
  companionCurrent: ['Companion', 'success', 'Companion opens these links on this computer.'],
  companionOtherPath: [
    'Other copy of Companion',
    'warning',
    'A copy of Companion in another place opens these links. It may be older, moved or deleted. Repair the handler to use this copy.',
    'Repair handler',
  ],
  legacyOpenLocally: [
    'Older helper',
    'warning',
    'The older OpenLocally helper opens these links, not Companion.',
    'Reclaim from OpenLocally',
    `Companion will open ${links} links instead of the older OpenLocally helper. The helper stays installed.`,
  ],
  otherHandler: [
    'Other app',
    'warning',
    'Another app opens these links, not Companion.',
    'Reclaim from other app',
    `Companion will open ${links} links instead of the app that does now. That app stays installed.`,
  ],
  unregistered: [
    'Not registered',
    'neutral',
    'No app opens these links yet.',
    'Register handler',
  ],
});
const UNKNOWN_HANDLER = ['Unknown', 'neutral', 'Companion couldn’t read which app opens these links.'];

const browserLinks = [
  createBrowserLink('openLocally', 'Open locally', 'creatorcrate-open://'),
  createBrowserLink('socialPoster', 'Social Poster', 'creatorcrate-social://'),
];

/** What the open dialog is about: the link and the status that the user saw. */
let confirming = null;
const linkDialog = setUpDialog('link', {
  onClose() {
    const { button } = confirming.link;
    (button.hidden ? linksRefresh : button).focus();
    // Skipped while the dialog was open.
    readLinks();
  },
  onConfirm: () => registerLink(confirming.link, confirming.seen),
});

function createBrowserLink(name, title, scheme) {
  const box = element('browser-link').content.cloneNode(true).firstElementChild;
  const part = (selector) => box.querySelector(selector);
  const button = part('button');
  part('h3').textContent = title;
  part('h3').id = `${name}-title`;
  part('.scheme').textContent = scheme;
  button.id = `${name}-register`;
  // Both links can have the same button.
  button.setAttribute('aria-labelledby', `${button.id} ${name}-title`);
  box.id = `${name}-link`;
  box.setAttribute('aria-labelledby', `${name}-title`);
  element('links').append(box);
  const link = {
    name,
    title,
    handlers: createHandlers(title),
    box,
    button,
    badge: part('.badge'),
    explanation: part('.explanation'),
    program: part('.program'),
    error: part('.error'),
    answer: part('.answer'),
    /** A key of `handlers`, null if it is unknown, or undefined until there is an answer. */
    status: undefined,
    /** Only the answer to the latest request counts. */
    requests: 0,
    registering: false,
  };
  button.addEventListener('click', () => {
    if (link.registering || !link.status) return;
    const consequence = link.handlers[link.status][4];
    if (!consequence) {
      registerLink(link, link.status);
      return;
    }
    confirming = { link, seen: link.status };
    element('link-dialog-text').textContent = consequence;
    linkDialog.showModal();
  });
  return link;
}

function sayAbout(link, text, ok = true) {
  link.answer.textContent = ok ? text : '';
  link.error.textContent = ok ? '' : text;
}

/** `renew` replaces what an earlier answer said, even if the status is still the same. */
function showLink(link, { status: received, program, result }, renew = false) {
  const status = received && Object.hasOwn(link.handlers, received) ? received : null;
  const changed = status !== link.status;
  link.status = status;
  const [name, tone, explanation, label, consequence] = status ? link.handlers[status] : UNKNOWN_HANDLER;
  link.badge.textContent = name;
  link.badge.className = `badge badge--${tone}`;
  // An error says it otherwise.
  link.explanation.textContent = status ? explanation : '';
  link.program.hidden = !program;
  link.program.querySelector('code').textContent = program ?? '';
  const focused = document.activeElement === link.button;
  link.button.hidden = !label;
  link.button.textContent = label ?? '';
  if (consequence) link.button.setAttribute('aria-haspopup', 'dialog');
  else link.button.removeAttribute('aria-haspopup');
  if (focused && !label) linksRefresh.focus({ preventScroll: true });
  if (changed && !renew) linksStatus.textContent = '';
  if (result) sayAbout(link, result.text, result.ok);
  else if (changed || renew) sayAbout(link, status ? '' : explanation, Boolean(status));
}

async function readLink(link, renew) {
  // That ends with the current status, too.
  if (link.registering) return;
  link.requests += 1;
  const request = link.requests;
  const view = await invoke('get_browser_link', { link: link.name }).catch(() => ({ status: null }));
  if (request === link.requests) showLink(link, view, renew);
}

/** Leaves the focus and what the user has typed alone. */
const readLinks = ({ renew = false } = {}) => Promise.all(browserLinks.map((link) => readLink(link, renew)));

/** `seen` is what the user agreed to replace. Companion refuses if it has changed. */
async function registerLink(link, seen) {
  if (link.registering) return;
  link.registering = true;
  link.requests += 1;
  link.box.setAttribute('aria-busy', 'true');
  link.button.setAttribute('aria-disabled', 'true');
  sayAbout(link, 'Registering Companion…');
  try {
    showLink(link, await invoke('register_browser_link', { link: link.name, seen }));
  } catch (error) {
    sayAbout(link, error?.message ?? 'Something went wrong. Try again.', false);
  }
  link.registering = false;
  link.box.removeAttribute('aria-busy');
  link.button.removeAttribute('aria-disabled');
}

linksRefresh.addEventListener('click', async () => {
  if (linksRefresh.hasAttribute('aria-disabled')) return;
  linksRefresh.setAttribute('aria-disabled', 'true');
  linksStatus.textContent = 'Checking…';
  await readLinks({ renew: true });
  const found = browserLinks.map(({ title, badge }) => `${title}: ${badge.textContent}.`);
  linksStatus.textContent = `Checked. ${found.join(' ')}`;
  linksRefresh.removeAttribute('aria-disabled');
});

/** Updates what is around the form. Rendering that again would discard what the user has typed. */
function showSurroundings({ linkFailure: failure, resettable: canReset }) {
  showLinkFailure(failure);
  resettable = canReset;
  offerReset();
}

async function refresh() {
  const { linkFailure: failure, resettable: canReset, ...next } = await invoke('get_setup_state');
  showSurroundings({ linkFailure: failure, resettable: canReset });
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
  const typed = input.value;
  setBusy(true);
  showResetting();
  try {
    await invoke('reset_app');
    await refresh();
  } catch (error) {
    // Nothing has changed.
    await refresh();
    if (visible('setup')) input.value = typed;
    resetError.textContent = error?.message ?? 'Something went wrong. Try again.';
    resetButton.focus();
  }
}

/** A dialog that opens on Cancel and keeps the focus on its buttons. `onClose` has to put it back. */
function setUpDialog(name, { onClose, onConfirm }) {
  const dialog = element(`${name}-dialog`);
  const cancel = element(`${name}-cancel`);
  const confirm = element(`${name}-confirm`);
  const close = () => {
    dialog.close();
    onClose();
  };
  cancel.addEventListener('click', close);
  confirm.addEventListener('click', () => {
    close();
    onConfirm();
  });
  dialog.addEventListener('cancel', (event) => {
    event.preventDefault();
    close();
  });
  const text = dialog.querySelector('.app-dialog-body');
  dialog.addEventListener('keydown', (event) => {
    // The text can be longer than the window, but never has the focus.
    const page = text.clientHeight;
    const distance = { ArrowUp: -40, ArrowDown: 40, PageUp: -page, PageDown: page }[event.key];
    const chord = event.altKey || event.ctrlKey || event.metaKey || event.shiftKey;
    if (distance && !chord) {
      event.preventDefault();
      text.scrollBy(0, distance);
    }
    if (event.key !== 'Tab') return;
    event.preventDefault();
    (document.activeElement === cancel ? confirm : cancel).focus();
  });
  keepHeaderUsable(dialog);
  return dialog;
}

/**
 * While a dialog is open, nothing outside of it reacts, and its backdrop gets the presses there.
 * This passes on those in the header, so that the window can still be moved and closed.
 */
function keepHeaderUsable(dialog) {
  const parts = ['.resize-north', '.app-dialog-close', '.app-dialog-header'];
  const partBelow = ({ target, clientX: x, clientY: y }) => {
    if (target !== dialog) return undefined;
    return parts.map((part) => document.querySelector(part)).find((part) => {
      const { left, right, top, bottom } = part.getBoundingClientRect();
      return x >= left && x < right && y >= top && y < bottom;
    });
  };
  let pressed;
  dialog.addEventListener('mousedown', (event) => {
    pressed = partBelow(event);
    // The focus stays on its button.
    if (event.target === dialog) event.preventDefault();
    if (pressed) pressed.dispatchEvent(new MouseEvent('mousedown', event));
  });
  dialog.addEventListener('click', (event) => {
    if (pressed?.matches('.app-dialog-close') && partBelow(event) === pressed) pressed.click();
  });
}

const resetDialog = setUpDialog('reset', {
  // What there was to reset may have gone in the meantime.
  onClose: () => (element('companion').hidden ? input : resetButton).focus(),
  onConfirm: reset,
});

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
// It has been confirmed already.
element('retry-reset').addEventListener('click', reset);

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
for (const event of ['companion:link-failed', 'companion:local-state']) {
  window.addEventListener(event, () => {
    invoke('get_setup_state').then(showSurroundings).catch(() => {});
  });
}
// Also sent whenever the window comes to the front.
window.addEventListener('companion:local-state', () => {
  if (!linksSection.hidden && !linkDialog.open) readLinks();
});
window.addEventListener('companion:changed', () => {
  refresh().catch(() => {});
});
window.addEventListener('companion:settings', () => {
  if (busy || resetDialog.open || linkDialog.open || !visible('recovery')) return;
  element('companion').scrollIntoView({ block: 'start' });
  resetButton.focus({ preventScroll: true });
  resetButton.scrollIntoView({ block: 'nearest' });
});

try {
  await refresh();
} catch {
  showForm();
}
