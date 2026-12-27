// The page of one Social Poster window. Companion decides what it shows, see `views.rs`. It names
// platforms and files with the identifiers from there, and never gets paths or tokens.

// Used directly because `withGlobalTauri` would also add its API to CreatorCrate's pages.
const { invoke } = window.__TAURI_INTERNALS__;

/** How far the pointer has to move before Windows starts a drag, in CSS pixels. */
const DRAG_DISTANCE = 4;
/** Previews that are asked for at once. Companion decodes only a few at the same time. */
const PREVIEWS_AT_ONCE = 3;
const SECTIONS = {
  preparing: 'preparing-title',
  'trust-server': 'trust-server-title',
  'trust-projects': 'trust-projects-title',
  'trust-folder': 'trust-folder-title',
  publishing: 'title',
  failed: 'failed-title',
};

const element = (id) => document.getElementById(id);

function create(tag, properties = {}, ...children) {
  const node = Object.assign(document.createElement(tag), properties);
  node.append(...children);
  return node;
}

function setText(node, text) {
  // Unchanged texts must not be announced again.
  if (node.textContent !== text) node.textContent = text;
}

function feedback(node, text, kind = '') {
  node.className = `${node.className.replace(/ (error|neutral)\b/g, '')}${kind && ` ${kind}`}`;
  node.textContent = text;
}

/** The same for a state that is shown again and again. */
function showState(node, text, kind = '') {
  if (node.textContent !== text) feedback(node, text, kind);
}

/** A button that can't be used keeps the focus. */
function enable(button, enabled) {
  if (enabled) button.removeAttribute('aria-disabled');
  else button.setAttribute('aria-disabled', 'true');
}

function onUse(button, action) {
  button.addEventListener('click', () => {
    if (button.getAttribute('aria-disabled') !== 'true') action();
  });
}

// ---- What the window shows

let view = null;
/** Tells one question from the next, which may look the same. */
let shown = '';
/** The platforms by their identifier, once the post is there. */
let platforms = new Map();
let current = null;

function showSection(id, question = '') {
  for (const other of Object.keys(SECTIONS)) element(other).hidden = other !== id;
  if (shown === id + question) return;
  shown = id + question;
  // Not on a button, so that a key pressed by accident decides nothing.
  element(SECTIONS[id]).focus();
}

function render() {
  for (const node of document.querySelectorAll('.origin')) setText(node, view.server ?? '');
  switch (view.phase) {
    case 'preparing': return renderPreparing();
    case 'question': return renderQuestion();
    case 'failed': return renderFailed();
    default: return renderPublishing();
  }
}

function renderPreparing() {
  const { server, step, done, total } = view;
  const progress = element('progress');
  if (total) {
    progress.max = total;
    progress.value = done;
  } else {
    progress.removeAttribute('value');
  }
  document.querySelector('#preparing .server').hidden = !server;
  setText(element('step'), total ? `${step}: ${done} of ${total} done` : `${step}…`);
  showSection('preparing');
}

function renderQuestion() {
  const { id, folder, parent } = view;
  for (const node of document.querySelectorAll('.folder')) setText(node, folder ?? '');
  for (const node of document.querySelectorAll('.parent')) setText(node, parent ?? '');
  // The folder of all projects is only there if Companion can offer it.
  const about = parent === null ? 'trust-folder' : 'trust-projects';
  showSection(folder === null ? 'trust-server' : about, id);
}

function renderFailed() {
  const { server, report } = view;
  forgetPreviews();
  platforms = new Map();
  element('failed-summary').textContent = report.summary;
  element('failed-details').replaceChildren(
    ...[
      ['Code', report.code],
      ['Kind', report.classification],
      ['Phase', report.phase],
      ['Platform', report.platform],
      ['Server', server],
    ].filter(([, value]) => value).flatMap(([name, value]) =>
      [create('dt', { textContent: name }), create('dd', { textContent: value })]),
  );
  element('report').value = report.text;
  showSection('failed');
}

function renderPublishing() {
  const first = platforms.size === 0;
  if (first) buildPublishing();
  else updateFiles();
  element('finishing').hidden = view.ready;
  element('work').inert = !view.ready;
  const files = view.platforms.some(({ assets }) => assets.length > 0);
  document.querySelector('footer').hidden = !files;
  element('open-downloads').hidden = !view.hasDownloads;
  setText(element('downloads-text'), view.hasDownloads
    ? 'Companion downloaded files for this post. They stay for 24 hours after this window is closed.'
    : 'All files are your originals on this computer.');
  showSection('publishing');
  // Everything is in place now, so the server can be told that the post is ready.
  if (!view.ready) invoke('confirm_social_view').catch(() => {});
  else if (!asked) askServer();
}

/** Whether this page has asked for what the server alone knows. */
let asked = false;

/** Nothing here waits for the answers: texts and files can be used already. */
function askServer() {
  asked = true;
  requestLink('load', 'load_social_release_link', { draft: null });
  checkPosting();
}

const checkPosting = () => requestPosting('check_social_posting').then(renderPosting);

// Only the latest state counts, so one more request is enough however often this is called.
let refreshing = null;
let again = false;

function refresh() {
  if (refreshing) {
    again = true;
    return refreshing;
  }
  refreshing = (async () => {
    do {
      again = false;
      try {
        view = await invoke('get_social_view');
        render();
      } catch (error) {
        // The window is about to close.
        console.error(error);
      }
    } while (again);
    refreshing = null;
  })();
  return refreshing;
}

// ---- Questions, reports and closing

// Companion knows which server and folders it has asked about, so only the choice is sent.
for (const button of document.querySelectorAll('[data-decision]')) {
  const { decision } = button.dataset;
  button.addEventListener('click', (event) => {
    // The second click of a double click may land on the next question.
    if (event.detail > 1 || view?.phase !== 'question') return;
    invoke('answer_social_question', { question: view.id, decision }).catch(refresh);
  });
}

for (const button of document.querySelectorAll('.close')) {
  button.addEventListener('click', () => invoke('close_social_window').catch(console.error));
}

// Only where nothing can be lost: elsewhere this would cancel the preparation, or discard
// texts that were entered. During a drag Escape belongs to Windows.
document.addEventListener('keydown', (event) => {
  if (event.key !== 'Escape' || event.defaultPrevented || event.isComposing || event.repeat) return;
  if (view?.phase === 'failed') invoke('close_social_window').catch(console.error);
});

/** The button copies with `copy` and tells the result next to it. */
function connectCopy(button, status, label, copy) {
  button.textContent = label;
  button.addEventListener('click', async () => {
    if (button.getAttribute('aria-disabled') === 'true') return;
    button.setAttribute('aria-disabled', 'true');
    // Only one text is on the clipboard.
    for (const other of document.querySelectorAll('.copy-status')) other.textContent = '';
    let failure = null;
    try {
      await copy();
    } catch (error) {
      failure = error.message ?? String(error);
    }
    button.removeAttribute('aria-disabled');
    button.textContent = failure === null ? label : 'Retry';
    if (failure === null) button.removeAttribute('aria-label');
    else button.setAttribute('aria-label', `Retry: ${label}`);
    feedback(status, failure ?? 'Copied.', failure === null ? '' : 'error');
  });
  status.classList.add('copy-status');
}

connectCopy(element('copy-report'), element('copy-report-status'), 'Copy report', () =>
  invoke('copy_social_report'));

element('open-downloads').addEventListener('click', async () => {
  const status = element('downloads-status');
  feedback(status, '');
  try {
    await invoke('open_social_downloads');
  } catch (error) {
    feedback(status, error.message, 'error');
  }
});

// ---- Platforms

function buildPublishing() {
  element('title').textContent = view.title;
  element('release').textContent = view.release;
  platforms = new Map(view.platforms.map((platform) => [platform.id, buildPlatform(platform)]));
  element('tabs').replaceChildren(...[...platforms.values()].map(({ tab }) => tab));
  element('panels').replaceChildren(...[...platforms.values()].map(({ panel }) => panel));
  showPlatform(view.platforms[0].id);
  renderLink();
  renderPosting();
}

function buildPlatform(platform) {
  const { id, name, title, body, assets } = platform;
  const panel = element('panel-template').content.firstElementChild.cloneNode(true);
  const find = (selector) => panel.querySelector(selector);
  const tab = create('button', { type: 'button', id: `tab-${id}` },
    create('span', { textContent: name }), create('span', { className: 'mark' }));
  tab.setAttribute('role', 'tab');
  tab.setAttribute('aria-controls', `panel-${id}`);
  tab.addEventListener('click', () => showPlatform(id));
  panel.id = `panel-${id}`;
  panel.setAttribute('aria-labelledby', tab.id);

  const texts = title === null
    ? [['body', 'Post text', 'Copy post text', body]]
    : [['title', 'Title', 'Copy title', title], ['body', 'Body', 'Copy body', body]];
  find('.texts').replaceChildren(...texts.map((text) => buildText(id, ...text)));

  const confirm = find('.confirm');
  const confirmation = find('.posted .feedback');
  confirmation.id = `confirmation-${id}`;
  confirm.setAttribute('aria-describedby', confirmation.id);
  find('.posted').setAttribute('aria-label', `Posting status for ${name}`);
  find('.posted .hint').textContent = `After you have published this post on ${name}, mark it as posted here. Companion can’t see that by itself.`;
  onUse(confirm, () => confirmPosted(id));

  const state = {
    id,
    name,
    tab,
    panel,
    assets,
    list: find('.list'),
    // Kept while another platform is shown.
    selected: new Set(assets.filter(({ problem }) => !problem).map((asset) => asset.id)),
    // Where a range starts, and the only file that Tab reaches.
    anchor: 0,
    active: 0,
  };
  state.list.setAttribute('aria-label', `Files for ${name}`);
  state.rows = assets.map(buildFile);
  state.list.replaceChildren(...state.rows);
  for (const selector of ['.select-all', '.select-none', '.count', '.list']) {
    find(selector).hidden = assets.length === 0;
  }
  find('.select-all').addEventListener('click', () => {
    selectAll(state);
    showSelection(state);
  });
  find('.select-none').addEventListener('click', () => {
    state.selected.clear();
    showSelection(state);
  });
  state.list.addEventListener('keydown', (event) => onListKey(state, event));
  assets.forEach((asset, index) => showAsset(state, index));
  showSelection(state);
  return state;
}

function buildText(platform, field, name, copyLabel, text) {
  const block = element('text-template').content.firstElementChild.cloneNode(true);
  const area = block.querySelector('textarea');
  area.id = `${platform}-${field}`;
  area.value = text;
  area.placeholder = 'Empty';
  area.rows = field === 'title' ? 1 : Math.min(Math.max(text.split('\n').length, 4), 12);
  const label = block.querySelector('label');
  label.htmlFor = area.id;
  label.textContent = name;
  // Copies what Companion has. A text area changes line endings.
  connectCopy(block.querySelector('.copy'), block.querySelector('.feedback'), copyLabel, () =>
    invoke('copy_social_text', { platform, field }));
  return block;
}

function showPlatform(id) {
  const changed = current !== platforms.get(id);
  current = platforms.get(id);
  for (const { tab, panel } of platforms.values()) {
    const active = tab === current.tab;
    tab.setAttribute('aria-selected', String(active));
    tab.tabIndex = active ? 0 : -1;
    panel.hidden = !active;
  }
  if (!changed) return;
  endPress();
  forgetPreviews();
  loadPreviews();
}

element('tabs').addEventListener('keydown', (event) => {
  if (event.ctrlKey || event.altKey || event.metaKey || event.shiftKey) return;
  const all = [...platforms.keys()];
  const index = all.indexOf(current.id);
  const target = {
    ArrowLeft: (index + all.length - 1) % all.length,
    ArrowRight: (index + 1) % all.length,
    Home: 0,
    End: all.length - 1,
  }[event.key];
  if (target === undefined) return;
  event.preventDefault();
  showPlatform(all[target]);
  current.tab.focus();
});

// ---- The release link

const linkInput = element('link-input');
const link = {
  /** What Companion knows. Its `link` is what the server had last. */
  view: null,
  /** What runs: `load`, `save` or nothing. */
  busy: '',
  /** What came of the last request, until the user goes on. */
  news: '',
  kind: '',
};

const serverLink = () => (link.view?.link ?? '').trim();
const isLinkEdited = () => Boolean(link.view?.loaded) && linkInput.value.trim() !== serverLink();

function renderLink() {
  const { view, busy } = link;
  const status = view?.status ?? 'idle';
  const loaded = Boolean(view?.loaded);
  const conflict = status === 'conflict';
  const editable = loaded && status !== 'unavailable';
  const edited = isLinkEdited();
  const free = editable && !busy && !conflict;
  linkInput.readOnly = !editable;
  linkInput.setAttribute('aria-invalid', String(status === 'invalid' && link.news !== ''));
  setText(element('link-current'), loaded ? serverLink() || 'No link' : busy ? '…' : 'Unknown');
  enable(element('link-save'), free && (edited || status === 'uncertain'));
  // While it is unknown what the server has, there is nothing to go back to.
  enable(element('link-discard'), free && edited && status !== 'uncertain');
  // Never takes an unsaved edit with it.
  enable(element('link-clear'), free && !edited && serverLink() !== '');
  enable(element('link-reload'), !busy && (view?.canReload ?? true));

  const banner = element('link-conflict');
  setText(element('link-theirs'), serverLink() || 'No link');
  setText(element('link-mine'), linkInput.value.trim() || 'No link');
  enable(element('link-use-theirs'), !busy);
  enable(element('link-keep-mine'), !busy);
  const focused = banner.contains(document.activeElement);
  banner.hidden = !conflict;
  if (!conflict && focused) linkInput.focus();

  if (busy) {
    showState(element('link-status'), busy === 'load' ? 'Loading the release link…' : 'Saving the release link…', 'neutral');
  } else if (link.news) {
    showState(element('link-status'), link.news, link.kind);
  } else {
    showState(element('link-status'), edited ? 'Not saved yet.' : '', 'neutral');
  }
}

/** `quiet` is what to say if Companion has nothing to say. */
async function requestLink(busy, command, args, quiet = '') {
  if (link.busy) return;
  const before = linkInput.value;
  const edited = isLinkEdited();
  link.busy = busy;
  renderLink();
  try {
    const view = await invoke(command, args);
    if (!link.view || view.revision >= link.view.revision) link.view = view;
    const { status, message } = link.view;
    // What the user has entered stays, unless they have decided against it. It is also newer
    // than this answer if it has changed since.
    const follows = !edited || args.choice === 'server' || linkInput.value.trim() === serverLink();
    if (follows && linkInput.value === before && status !== 'conflict') linkInput.value = serverLink();
    link.news = message || quiet;
    link.kind = ['idle', 'saved'].includes(status) ? '' : 'error';
    if (link.news && link.kind === '' && isLinkEdited()) link.news += ' Your latest change isn’t saved yet.';
  } catch (error) {
    link.news = error.message ?? String(error);
    link.kind = 'error';
  }
  link.busy = '';
  renderLink();
}

const saveLink = () => requestLink('save', 'save_social_release_link', { link: linkInput.value });
const resolveLink = (choice, quiet) =>
  requestLink('save', 'resolve_social_link_conflict', { choice, link: linkInput.value }, quiet);

linkInput.addEventListener('input', () => {
  // These stay true until the server has been asked again.
  if (!['uncertain', 'conflict', 'unavailable'].includes(link.view?.status)) link.news = '';
  renderLink();
});
linkInput.addEventListener('keydown', (event) => {
  if (event.key === 'Enter' && !event.isComposing && !event.repeat) element('link-save').click();
});
onUse(element('link-save'), saveLink);
onUse(element('link-clear'), () => {
  // If this fails, the empty field is the user's edit.
  linkInput.value = '';
  saveLink();
});
onUse(element('link-discard'), () => {
  linkInput.value = serverLink();
  link.news = 'Your change was discarded.';
  link.kind = 'neutral';
  renderLink();
});
onUse(element('link-reload'), () =>
  requestLink('load', 'load_social_release_link', { draft: isLinkEdited() ? linkInput.value : null }, 'Reloaded.'));
onUse(element('link-use-theirs'), () => resolveLink('server', 'Your link was discarded.'));
onUse(element('link-keep-mine'), () => resolveLink('mine'));

// ---- Mark as posted

const posting = {
  /** What Companion knows about all platforms, and what the server counts. */
  view: null,
  /** The platforms whose confirmation runs. */
  busy: new Set(),
};
/** What a state is called on the tab, and in the panel. */
const POSTING_STATES = {
  ready: ['', 'Not posted'],
  confirming: ['Confirming…', 'Confirming…'],
  posted: ['Posted', 'Posted'],
  uncertain: ['Not confirmed', 'Not confirmed'],
  failed: ['Not confirmed', 'Not confirmed'],
  unavailable: ['', 'Can’t be confirmed here'],
};

const postingOf = (id) =>
  posting.view?.platforms.find(({ platform }) => platform === id) ?? { status: 'ready', message: '' };

/** Only the server counts, because the release may have more platforms than this post. */
function totalText() {
  const total = posting.view?.total;
  if (!total) return '';
  return total.isComplete ? 'All platforms posted' : `Posted: ${total.postedCount} of ${total.totalCount}`;
}

function confirmationText({ status, message, postedAt }) {
  if (status !== 'posted') return message;
  const date = new Date(`${postedAt.replace(' ', 'T')}Z`);
  return `You confirmed this on ${date.toLocaleString([], { dateStyle: 'medium', timeStyle: 'short' })}.`;
}

function renderPosting() {
  setText(element('posted-total'), totalText());
  element('posted-total').hidden = !totalText();
  element('posted-total').classList.toggle('complete', posting.view?.total?.isComplete === true);
  for (const { id, tab, panel } of platforms.values()) {
    const row = postingOf(id);
    const busy = posting.busy.has(id);
    const status = busy ? 'confirming' : row.status;
    const [onTab, inPanel] = POSTING_STATES[status];
    for (const [node, text] of [[tab.querySelector('.mark'), onTab], [panel.querySelector('.state'), inPanel]]) {
      setText(node, text);
      node.dataset.state = status;
    }
    // Explains a button that has nothing left to do.
    panel.querySelector('.posted .hint').hidden = ['posted', 'unavailable'].includes(row.status);
    const button = panel.querySelector('.confirm');
    const again = ['uncertain', 'failed'].includes(row.status);
    setText(button, again ? 'Retry confirmation' : row.status === 'posted' ? 'Marked as posted' : 'Mark as posted');
    enable(button, !busy && !['posted', 'unavailable'].includes(row.status));
    showState(panel.querySelector('.posted .feedback'),
      busy ? 'Telling CreatorCrate that this post is published…' : confirmationText(row),
      busy ? 'neutral' : row.status === 'posted' ? '' : 'error');
  }
}

async function requestPosting(command, platform) {
  try {
    const next = await invoke(command, { platform });
    if (!posting.view || next.revision >= posting.view.revision) posting.view = next;
  } catch (error) {
    // The window is about to close.
    console.error(error);
  }
}

/** Belongs to this platform, whichever is shown when the answer arrives. */
async function confirmPosted(id) {
  if (posting.busy.has(id)) return;
  const again = ['uncertain', 'failed'].includes(postingOf(id).status);
  posting.busy.add(id);
  renderPosting();
  await requestPosting(again ? 'retry_social_confirmation' : 'confirm_social_posted', id);
  posting.busy.delete(id);
  renderPosting();
  const row = postingOf(id);
  const news = row.status === 'posted' ? `Marked as posted. ${totalText()}.` : row.message;
  element('posting-news').textContent = `${platforms.get(id)?.name}: ${news}`;
}

// ---- Files

const SIZES = ['bytes', 'KB', 'MB', 'GB'];

function sizeText(bytes) {
  const unit = bytes < 1000 ? 0 : Math.min(Math.floor(Math.log10(bytes) / 3), SIZES.length - 1);
  const digits = unit === 0 ? 0 : 1;
  return `${(bytes / 1000 ** unit).toLocaleString('en', { maximumFractionDigits: digits })} ${SIZES[unit]}`;
}

function buildFile({ name, role, size, location }, index) {
  const row = create('div', { className: 'file', draggable: false },
    create('span', { className: 'check' }),
    create('span', { className: 'thumbnail' }),
    create('span', { className: 'about' },
      create('bdi', { className: 'name', textContent: name }),
      create('span', { className: 'details', textContent: `${role} · ${sizeText(size)}` }),
      create('bdi', { className: 'details', textContent: location }),
      create('span', { className: 'badge' })));
  row.querySelector('.check').setAttribute('aria-hidden', 'true');
  row.setAttribute('role', 'option');
  row.dataset.index = index;
  return row;
}

/** Shows whether the file can be used, which may change at any time. */
function showAsset(state, index) {
  const { local, problem } = state.assets[index];
  const row = state.rows[index];
  row.classList.toggle('unusable', Boolean(problem));
  const badge = row.querySelector('.badge');
  badge.classList.toggle('unavailable', Boolean(problem));
  setText(badge, problem ? `Unavailable: ${problem}` : local ? 'Local' : 'Staged');
  badge.title = local ? 'Your original file on this computer' : 'Downloaded by Companion';
  showThumbnail(state, index);
}

function updateFiles() {
  for (const { id, assets } of view.platforms) {
    const state = platforms.get(id);
    const before = state.assets;
    state.assets = assets;
    assets.forEach(({ problem }, index) => {
      if (before[index].problem !== problem) showAsset(state, index);
    });
    showSelection(state);
  }
  loadPreviews();
}

const selectedIds = ({ assets, selected }) =>
  assets.map(({ id }) => id).filter((id) => selected.has(id));

function showSelection(state) {
  const { assets, rows, selected, active, panel } = state;
  assets.forEach(({ id }, index) => {
    rows[index].setAttribute('aria-selected', String(selected.has(id)));
    rows[index].tabIndex = index === active ? 0 : -1;
  });
  setText(panel.querySelector('.count'), `${selected.size} of ${assets.length} selected`);
  setText(panel.querySelector('.guidance'), guidance(state));
}

function guidance({ assets, selected }) {
  if (assets.length === 0) return 'This post has no files.';
  if (selected.size === 0) return 'Select the files that you want to attach.';
  if (assets.some(({ id, problem }) => problem && selected.has(id))) {
    return 'The selection contains files that can’t be used any more, so it can’t be dragged. Leave them out, or prepare the post again in CreatorCrate.';
  }
  return selected.size === 1
    ? 'Drag the selected file to the website or app to attach it.'
    : `Drag any selected file to the website or app to attach all ${selected.size}, in this order.`;
}

function selectOnly(state, index) {
  state.selected = new Set([state.assets[index].id]);
  state.anchor = state.active = index;
}

function selectRange(state, index) {
  const [from, to] = [Math.min(state.anchor, index), Math.max(state.anchor, index)];
  state.selected = new Set(state.assets.slice(from, to + 1).map(({ id }) => id));
  state.active = index;
}

function toggle(state, index) {
  const { id } = state.assets[index];
  if (!state.selected.delete(id)) state.selected.add(id);
  state.anchor = state.active = index;
}

function selectAll(state) {
  state.selected = new Set(state.assets.map(({ id }) => id));
}

function onListKey(state, event) {
  if (event.altKey || event.metaKey) return;
  const last = state.assets.length - 1;
  const target = {
    ArrowUp: Math.max(state.active - 1, 0),
    ArrowDown: Math.min(state.active + 1, last),
    Home: 0,
    End: last,
  }[event.key];
  if (target !== undefined) {
    if (event.shiftKey) selectRange(state, target);
    else if (event.ctrlKey) state.active = target;
    else selectOnly(state, target);
  } else if (event.key === ' ') {
    toggle(state, state.active);
  } else if (event.key.toLowerCase() === 'a' && event.ctrlKey) {
    selectAll(state);
  } else {
    return;
  }
  event.preventDefault();
  showSelection(state);
  state.rows[state.active].focus();
}

// ---- Previews

/** Goes up whenever earlier requests no longer matter. */
let generation = 0;
const addresses = new Map();
/** Files that turned out to have no preview. */
const withoutPreview = new Set();
const requested = new Set();

function showThumbnail(state, index) {
  const { id, name, kind, problem } = state.assets[index];
  const box = state.rows[index].querySelector('.thumbnail');
  const show = (className, ...content) => {
    box.className = `thumbnail ${className}`.trim();
    box.replaceChildren(...content);
  };
  const extension = name.slice(name.lastIndexOf('.') + 1).toUpperCase();
  if (problem) show('unavailable', 'Unavailable');
  else if (kind !== 'image') show('symbol', extension);
  else if (withoutPreview.has(id)) show('failed', 'No preview');
  // Pictures are only loaded for the platform that is shown.
  else if (addresses.has(id) && state === current) {
    const image = create('img', { src: addresses.get(id), alt: '', draggable: false });
    image.addEventListener('error', () => {
      // Its address may have been withdrawn in the meantime.
      if (addresses.get(id) !== image.getAttribute('src')) return;
      withoutPreview.add(id);
      forgetPreview(id);
      showThumbnail(state, index);
    });
    show('', image);
  } else show('symbol', extension);
}

function forgetPreview(id) {
  URL.revokeObjectURL(addresses.get(id));
  addresses.delete(id);
}

function forgetPreviews() {
  generation += 1;
  requested.clear();
  for (const id of [...addresses.keys()]) forgetPreview(id);
  for (const state of platforms.values()) {
    state.assets.forEach((asset, index) => showThumbnail(state, index));
  }
}

/** Asks for the previews that are missing, a few at a time and from the first file on. */
async function loadPreviews() {
  const state = current;
  const started = generation;
  // Until then nobody looks whether files are still there.
  if (!view.ready) return;
  while (started === generation && requested.size < PREVIEWS_AT_ONCE) {
    const index = state.assets.findIndex(({ id, kind, problem }) =>
      kind === 'image' && !problem && !addresses.has(id) && !withoutPreview.has(id) && !requested.has(id));
    if (index < 0) return;
    loadPreview(state, index, started);
  }
}

async function loadPreview(state, index, started) {
  const { id } = state.assets[index];
  requested.add(id);
  let picture = null;
  let failure = null;
  try {
    picture = await invoke('get_social_preview', { asset: id });
  } catch (error) {
    failure = error.code;
  }
  // Another platform is shown now, and everything was forgotten.
  if (started !== generation) return;
  requested.delete(id);
  if (picture) {
    const blob = new Blob([new Uint8Array(picture)], { type: 'image/png' });
    addresses.set(id, URL.createObjectURL(blob));
  } else {
    // Says nothing about whether the file can be used. That is asked for separately.
    withoutPreview.add(id);
  }
  showThumbnail(state, index);
  if (failure === 'file_unavailable') {
    // It gets another chance once the file is back.
    withoutPreview.delete(id);
    await refresh();
    return;
  }
  loadPreviews();
}

window.addEventListener('pagehide', forgetPreviews);

// ---- Dragging

// The press of the primary button on a file that may still become a drag.
let press = null;
// What a click does if it doesn't become a drag. Pressing a selected file must keep the
// others selected, because they are dragged together.
let onClick = null;
let presses = 0;

// Every press is reported on Linux, also one that isn't on a file, so that a drag can never
// start with what an earlier press selected. The number has to grow across reloads.
function arm(assets) {
  if (!view?.dragsStartNatively || !view.ready || !current) return;
  presses = Math.max(presses + 1, Date.now());
  invoke('arm_social_drag', { platform: current.id, press: presses, assets }).catch(console.error);
}

function endPress() {
  press = onClick = null;
}

function cancelPress() {
  endPress();
  arm([]);
}

const rowIndex = (target) => {
  const row = target instanceof Element ? target.closest('.file') : null;
  return row ? Number(row.dataset.index) : -1;
};

document.addEventListener('pointerdown', (event) => {
  endPress();
  const index = rowIndex(event.target);
  if (index < 0) return arm([]);
  const state = current;
  if (event.button !== 0) return arm([]);
  if (event.pointerType !== 'mouse' || event.target.closest('.check')) {
    onClick = () => toggle(state, index);
    return arm([]);
  }
  const wasSelected = state.selected.has(state.assets[index].id);
  if (event.shiftKey) {
    selectRange(state, index);
  } else if (event.ctrlKey) {
    if (wasSelected) onClick = () => toggle(state, index);
    else toggle(state, index);
  } else if (wasSelected) {
    onClick = () => selectOnly(state, index);
  } else {
    selectOnly(state, index);
  }
  showSelection(state);
  press = { x: event.clientX, y: event.clientY };
  arm(selectedIds(state));
});

document.addEventListener('pointermove', (event) => {
  // Without a button the release happened elsewhere.
  if (!(event.buttons & 1)) press = null;
  if (!press || view.dragsStartNatively) return;
  if (Math.hypot(event.clientX - press.x, event.clientY - press.y) < DRAG_DISTANCE) return;
  endPress();
  invoke('start_social_drag', { platform: current.id, assets: selectedIds(current) })
    .catch(({ message }) => showDrag('Failed', message));
});

document.addEventListener('pointerup', () => {
  press = null;
});

element('panels').addEventListener('click', (event) => {
  if (rowIndex(event.target) < 0) return;
  onClick?.();
  onClick = null;
  showSelection(current);
});

function showDrag(outcome, message) {
  const kind = { Copied: '', Cancelled: 'neutral' }[outcome] ?? 'error';
  feedback(current.panel.querySelector('.drag-status'), message, kind);
}

window.addEventListener('social:drag', ({ detail: { outcome, message } }) => {
  endPress();
  if (!current) return;
  showDrag(outcome, message);
  // A file may have disappeared.
  if (outcome === 'ValidationFailed') refresh();
});

// Files never have a menu. On Windows, Companion also asks before it shows one anywhere, and until a
// click is known to be somewhere else, it may have been on a file. WebKitGTK doesn't wait for that.
let menuBesideFiles = false;
document.addEventListener('contextmenu', (event) => {
  menuBesideFiles = rowIndex(event.target) < 0;
  if (!menuBesideFiles) event.preventDefault();
}, true);
window.addEventListener('social:menu', (event) => {
  if (menuBesideFiles) event.preventDefault();
});

window.addEventListener('blur', cancelPress);
document.addEventListener('visibilitychange', () => {
  if (document.hidden) cancelPress();
});

// The browser's own drag must never replace the native one, and files dropped here must not
// be opened.
document.addEventListener('dragstart', (event) => event.preventDefault());
for (const type of ['dragenter', 'dragover', 'drop']) {
  document.addEventListener(type, (event) => {
    event.preventDefault();
    event.dataTransfer.dropEffect = 'none';
  });
}

window.addEventListener('social:changed', refresh);
// The user may have moved or restored files.
window.addEventListener('focus', () => {
  if (view?.phase !== 'publishing' || !view.ready) return;
  refresh();
  // The server couldn't be asked before.
  if (asked && posting.view && !posting.view.total) checkPosting();
});

refresh();
