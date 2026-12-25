// Adds "Companion Settings" to CreatorCrate: an entry in both settings menus and the page it
// opens, which takes the place of the current page's content. Also asks whether to save a
// login, and tells the user when an Open locally link didn't work.
//
// Runs in strict mode in every document of `main` before the page's own scripts, and in
// subframes on Windows. The page gets no access to Companion. What the user asks for only
// starts a navigation to a reserved address with `secret` in it, which Companion cancels.
// Companion in turn sends the event `channel`.
({ origin, version, channel, secret, offersMappings, passwordStorage }) => {
  if (window !== window.top) return;
  if (window.location.origin !== origin) return;

  const KEY = 'companion-settings';
  const TITLE = 'Companion Settings';
  // The address stays that of the page below, so that reloading it works.
  const HASH = '#companion-settings';
  // A page of its own that is opened from there.
  const PERMISSIONS_HASH = `${HASH}/social-permissions`;
  const PERMISSIONS_TITLE = 'Social Poster permissions';
  const DESKTOP_MENU = '.app-nav-link[data-nav-key="settings"] + .app-nav-children';
  const MOBILE_MENU = '.mobile-nav-link[data-nav-key="settings"] + .mobile-nav-children';
  const SVG = 'http://www.w3.org/2000/svg';

  const address = () => window.location.pathname + window.location.search;

  /** Which page of Companion the address is for: `settings`, `permissions` or null. */
  function wantedPage() {
    const { hash } = window.location;
    if (hash === HASH) return 'settings';
    return hash === PERMISSIONS_HASH ? 'permissions' : null;
  }

  // Functions from before the page could replace them. Whatever leads to a request uses only
  // these, so that the page can't get hold of a callback and call it instead of the user.
  const { apply } = Reflect;
  const { stopImmediatePropagation } = Event.prototype;
  const { addEventListener } = EventTarget.prototype;
  const defer = window.setTimeout;
  const encodeText = window.encodeURIComponent;
  const hasOwn = Object.hasOwn;
  const isArray = Array.isArray;
  const getter = (type, name) => Object.getOwnPropertyDescriptor(type.prototype, name).get;
  const readTarget = getter(Event, 'target');
  const readLabels = getter(HTMLButtonElement, 'labels');
  const readValue = getter(HTMLInputElement, 'value');
  const readKey = getter(KeyboardEvent, 'key');

  // The Navigation API would show the address of a request to scripts of the page, and pages
  // with unsaved input would ask whether to leave. These listeners come first and don't read
  // the event.
  let requesting = false;
  const hideRequest = (event) => {
    if (requesting) apply(stopImmediatePropagation, event, []);
  };
  window.navigation?.addEventListener('navigate', hideRequest, true);
  window.addEventListener('beforeunload', hideRequest, true);

  function encode(value) {
    try {
      return apply(encodeText, window, [value]);
    } catch {
      // Half of a surrogate pair. Companion refuses the empty text.
      return '';
    }
  }

  // The page can forge messages, and an object in one can turn into another text every time
  // it is used. So only plain texts are taken from them, each read once.
  const asText = (value) => (typeof value === 'string' ? value : '');

  /** Asks Companion for something. It answers with a message, if at all. */
  function request(action, ...parameters) {
    let destination = `creatorcrate-companion:${action}?${secret}`;
    for (let index = 0; index < parameters.length; index += 1) {
      destination += `&${encode(parameters[index])}`;
    }
    requesting = true;
    try {
      // The page can replace neither `location` nor its methods.
      window.location.assign(destination);
    } finally {
      requesting = false;
    }
  }

  // The element of the current click. A label passes clicks on to its button, and not every
  // WebView marks them as untrusted if a script clicked the label.
  let clicked = null;
  window.addEventListener('click', (event) => {
    clicked = apply(readTarget, event, []);
    try {
      if (apply(readLabels, clicked, [])[0]) clicked = null;
    } catch {
      // Not a button.
    }
  }, true);

  /** Calls `action` only if the user clicks `button` or presses it with the keyboard. */
  function onUserClick(button, action) {
    apply(addEventListener, button, ['click', (event) => {
      if (event.isTrusted && clicked === button) action();
    }]);
  }

  function create(tag, attributes, ...children) {
    const element = document.createElement(tag);
    for (const [name, value] of Object.entries(attributes)) element.setAttribute(name, value);
    element.append(...children);
    return element;
  }

  // ---- Navigation entry

  function createIcon() {
    const icon = document.createElementNS(SVG, 'svg');
    const attributes = {
      viewBox: '0 0 24 24',
      fill: 'none',
      stroke: 'currentColor',
      'stroke-width': '2',
      'aria-hidden': 'true',
      focusable: 'false',
    };
    for (const [name, value] of Object.entries(attributes)) icon.setAttribute(name, value);
    const shape = document.createElementNS(SVG, 'path');
    shape.setAttribute('d', 'M3 5h18v14H3zM3 9h18M7 5v4');
    icon.append(shape);
    return icon;
  }

  function createEntry(prefix) {
    // CreatorCrate uses the same label class in both menus.
    const label = create('span', { class: 'app-nav-child-label' }, TITLE);
    const link = create(
      'a',
      { class: `${prefix}-child-link`, 'data-nav-key': KEY, href: HASH },
      createIcon(),
      label,
    );
    link.addEventListener('click', (event) => {
      event.preventDefault();
      open();
    });
    // The middle button would open another window.
    link.addEventListener('auxclick', (event) => event.preventDefault());
    return { item: create('li', { class: `${prefix}-child-item` }, link), link, label };
  }

  function addEntry(selector, prefix) {
    const menu = document.querySelector(selector);
    if (!menu || menu.querySelector(`[data-nav-key="${KEY}"]`)) return menu;
    const { item, link, label } = createEntry(prefix);
    if (selector === DESKTOP_MENU) {
      // The sidebar is 240px wide at any text size, so enlarged text has to wrap. The
      // minimum keeps the usual size on one line while the sidebar is still opening.
      link.style.whiteSpace = 'normal';
      label.style.minWidth = '120px';
    }
    menu.append(item);
    textSize.observe(item);
    return menu;
  }

  // CreatorCrate opens this menu to at most 20rem and hides the rest. Eleven entries only
  // just fit, and no longer do once the text alone is enlarged. Its CSP blocks added style
  // sheets, so an inline height has to follow the open state.
  function fitMenu(menu) {
    // Unlike the height, the margin isn't animated and tells at once whether it is open.
    const open = parseFloat(getComputedStyle(menu).marginTop) > 0;
    menu.style.maxHeight = open ? `${menu.scrollHeight + 1}px` : '';
  }

  // ---- Settings page

  /** The settings page while it is shown. */
  let view = null;
  /** Address of the content that belongs to this document. */
  let contentAddress = address();

  /** Gives buttons the look and state of disabled ones without dropping keyboard focus. */
  function setBusy(element, busy, buttons) {
    element.setAttribute('aria-busy', String(busy));
    for (const button of buttons) {
      if (busy) button.setAttribute('aria-disabled', 'true');
      else button.removeAttribute('aria-disabled');
    }
  }

  /** Where a section says how a request went. */
  function createAnswer() {
    const status = create('p', { class: 'help-text', role: 'status' });
    const error = create('div', { role: 'alert' });
    const say = (text, ok = true) => {
      status.textContent = ok ? text : '';
      error.replaceChildren(...(ok ? [] : [create('div', { class: 'error-summary', style: 'margin: 0' }, text)]));
    };
    return { element: create('div', {}, status, error), say };
  }

  function createSection(title, ...children) {
    const heading = create('h2', { tabindex: '-1' }, title);
    const element = create(
      'div',
      { class: 'settings-section', style: 'overflow-wrap: anywhere' },
      heading,
      create(
        'div',
        { class: 'settings-open-locally-section-body settings-open-locally-mapping-body' },
        ...children,
      ),
    );
    return { element, heading };
  }

  const createText = (...content) => create('p', { class: 'help-text' }, ...content);
  const createCode = (value) => create('code', {}, value);
  const createActions = (...buttons) => create('div', { class: 'form-actions', style: 'flex-wrap: wrap' }, ...buttons);
  const createButton = (label, kind = 'secondary') => create('button', { type: 'button', class: `button button-${kind}` }, label);

  function createRow(name, ...value) {
    return create(
      'div',
      { class: 'kv' },
      create('span', { class: 'kv-key' }, name),
      create('span', { class: 'kv-value' }, ...value),
    );
  }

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

  /** `action` is the request that registers Companion for `scheme`. */
  function createHandlerSection({ id, title, links, scheme, action }) {
    const handlers = createHandlers(links);
    const isStatus = (value) => typeof value === 'string' && hasOwn(handlers, value);
    const badge = create('span', { class: 'status-badge status-badge--neutral' }, 'Checking…');
    const explanation = createText();
    const program = createCode('');
    const programRow = createRow('Registered program', program);
    const refresh = createButton('Refresh');
    const register = createButton('', 'primary');
    const answer = createAnswer();
    const { element } = createSection(
      title,
      createText(
        'Which app this computer starts for ',
        createCode(scheme),
        ' links in other browsers and apps. Links you click in Companion always open with Companion.',
      ),
      createRow('Current handler', badge),
      programRow,
      explanation,
      createActions(refresh, register),
      answer.element,
      createText('This is the registration for your user account. If you chose an app for these links in your system’s settings, that choice may take precedence and isn’t shown here.'),
    );
    register.hidden = true;
    programRow.hidden = true;

    /** A key of `handlers`, or null if it is unknown. */
    let status = null;
    /** `refresh`, `register` or, while nothing the user asked for is running, null. */
    let pending = null;
    const confirmation = createConfirmation({
      id,
      title: 'Let Companion open these links?',
      confirmLabel: 'Reclaim handler',
      opener: register,
      onConfirm: () => startRegistration(confirming),
    });
    /** The status in the open dialog. */
    let confirming = null;

    function setPending(value) {
      pending = value;
      setBusy(element, value !== null, [refresh, register]);
    }

    function refreshHandler() {
      if (pending) return;
      setPending('refresh');
      answer.say('Checking the handler…');
      request('refresh');
    }

    // `seen` is what the user agreed to replace. `status` could change at any time: the page
    // can forge messages, even from functions that it has replaced and that are called here.
    function startRegistration(seen) {
      if (pending) return;
      setPending('register');
      answer.say('Registering Companion…');
      // Companion refuses if this is no longer the current status.
      request(action, seen);
    }

    onUserClick(refresh, refreshHandler);
    onUserClick(register, () => {
      if (pending) return;
      const seen = status;
      if (!isStatus(seen) || !handlers[seen][3]) return;
      const consequence = handlers[seen][4];
      if (!consequence) {
        startRegistration(seen);
        return;
      }
      confirming = seen;
      confirmation.open(consequence);
    });

    function update(view) {
      const received = view.status;
      status = isStatus(received) ? received : null;
      // Destructuring would hand the array to an iterator that the page can replace, and that
      // could then remove what the user has to confirm.
      const handler = status === null ? UNKNOWN_HANDLER : handlers[status];
      const name = handler[0];
      const label = handler[3];
      badge.textContent = name;
      badge.className = `status-badge status-badge--${handler[1]}`;
      explanation.textContent = handler[2];
      const registered = asText(view.program);
      program.textContent = registered;
      programRow.hidden = !registered;
      const focused = document.activeElement === register;
      register.hidden = !label;
      register.textContent = label ?? '';
      if (label) {
        // The dialog opens only when there is something to confirm.
        if (handler[4]) register.setAttribute('aria-haspopup', 'dialog');
        else register.removeAttribute('aria-haspopup');
      } else {
        if (confirmation.dialog.open) confirmation.close();
        if (focused) refresh.focus({ preventScroll: true });
      }
      const { result } = view;
      if (result) {
        if (pending !== 'register') return;
        setPending(null);
        answer.say(asText(result.text), result.ok === true);
      } else if (pending === 'refresh') {
        setPending(null);
        answer.say(`Checked. Current handler: ${name}.`);
      }
    }
    return { element, confirmation, update };
  }

  function createInput(id, label, example) {
    const error = create('span', { class: 'field-error-message', id: `${id}-error`, role: 'alert' });
    const input = create('input', {
      type: 'text',
      id,
      maxlength: '1024',
      autocomplete: 'off',
      autocapitalize: 'none',
      spellcheck: 'false',
      placeholder: example,
    });
    const element = create(
      'div',
      { class: 'field' },
      create('label', { for: id }, label),
      input,
      error,
      create('span', { class: 'help-text', id: `${id}-hint` }, `Example: ${example}`),
    );
    const setError = (text) => {
      error.textContent = text;
      element.classList.toggle('field-error', Boolean(text));
      if (text) input.setAttribute('aria-invalid', 'true');
      else input.removeAttribute('aria-invalid');
      input.setAttribute('aria-describedby', text ? `${id}-error ${id}-hint` : `${id}-hint`);
    };
    setError('');
    input.addEventListener('input', () => setError(''));
    return { element, input, setError };
  }

  /**
   * The entries in a message, copied so that the page can't change them afterwards. Each has
   * the texts `first` and `second`.
   */
  function copyEntries(received, first, second) {
    // Without a prototype, whose setters the page could define.
    const copies = { __proto__: null, length: 0 };
    if (!isArray(received)) return copies;
    for (let index = 0; index < received.length; index += 1) {
      const entry = received[index];
      const one = entry?.[first];
      const other = entry?.[second];
      if (typeof one === 'string' && typeof other === 'string') {
        copies[copies.length] = { __proto__: null, [first]: one, [second]: other };
        copies.length += 1;
      }
    }
    return copies;
  }

  function sameEntries(one, other, first, second) {
    if (one.length !== other.length) return false;
    for (let index = 0; index < one.length; index += 1) {
      if (one[index][first] !== other[index][first]) return false;
      if (one[index][second] !== other[index][second]) return false;
    }
    return true;
  }

  const createList = () => create('ul', { role: 'list', style: 'list-style: none; margin: 0; padding: 0' });

  function createListItem(content, ...buttons) {
    return create(
      'li',
      {
        class: 'kv',
        style: 'flex-wrap: wrap; align-items: center; padding: 0.625rem 0',
      },
      create(
        'span',
        { style: 'flex: 1 1 12rem; min-width: 0; overflow-wrap: anywhere', class: 'kv-value' },
        ...content,
      ),
      create('span', { style: 'display: flex; gap: 0.5rem' }, ...buttons),
    );
  }

  function createMappingsSection() {
    const list = createList();
    const none = createText('Loading…');
    const problem = create('p', { style: 'margin: 0' });
    const clear = createButton('Clear mappings', 'danger');
    clear.setAttribute('aria-haspopup', 'dialog');
    const unusable = create('div', { class: 'error-summary' }, problem, createActions(clear));
    const windowsRoot = createInput('companion-windows-root', 'Windows folder', 'D:\\Projects');
    const linuxMount = createInput('companion-linux-mount', 'Folder on this computer', '/mnt/projects');
    const fields = { __proto__: null, windowsRoot, linuxMount };
    const formTitle = create('h3', { id: 'companion-mapping-title', style: 'margin: 0' }, 'Add mapping');
    const save = createButton('Add mapping', 'primary');
    const cancel = createButton('Cancel');
    const form = create(
      'div',
      {
        role: 'group',
        'aria-labelledby': 'companion-mapping-title',
        style: 'display: flex; flex-direction: column; gap: 0.625rem',
      },
      formTitle,
      windowsRoot.element,
      linuxMount.element,
      createActions(save, cancel),
    );
    const answer = createAnswer();
    const { element, heading } = createSection(
      'Linux folder mappings',
      createText(
        'CreatorCrate’s Open locally links name Windows folders. A mapping tells Companion where the same folder is mounted on this computer, for example ',
        createCode('D:\\Projects'),
        ' → ',
        createCode('/mnt/projects'),
        '.',
      ),
      createText(
        'Open locally links appear only after the Windows projects path (',
        createCode('open_locally.windows_projects_path'),
        ') is set in CreatorCrate’s own Open locally settings. Mappings don’t replace that setting. Add one for the Windows path you set there.',
      ),
      none,
      list,
      unusable,
      form,
      answer.element,
    );
    unusable.hidden = true;
    cancel.hidden = true;

    /** From [`copyEntries`]. Never given to a function that the page can replace. */
    let entries = copyEntries(null, 'windowsRoot', 'linuxMount');
    /** The Windows folder of the mapping in the form, or null for a new one. */
    let editing = null;
    let pending = false;
    const confirmation = createConfirmation({
      id: 'companion-mappings',
      title: 'Clear all mappings?',
      confirmLabel: 'Clear mappings',
      opener: clear,
      onConfirm: clearMappings,
    });

    function setPending(value, text) {
      pending = value;
      setBusy(element, value, element.querySelectorAll('button'));
      windowsRoot.input.readOnly = value;
      linuxMount.input.readOnly = value;
      if (value) answer.say(text);
    }

    function edit(entry) {
      editing = entry?.windowsRoot ?? null;
      windowsRoot.input.value = entry?.windowsRoot ?? '';
      linuxMount.input.value = entry?.linuxMount ?? '';
      windowsRoot.setError('');
      linuxMount.setError('');
      formTitle.textContent = entry ? `Edit mapping for ${entry.windowsRoot}` : 'Add mapping';
      save.textContent = entry ? 'Save mapping' : 'Add mapping';
      cancel.hidden = !entry;
    }

    function saveMapping() {
      if (pending) return;
      const root = apply(readValue, windowsRoot.input, []);
      const mount = apply(readValue, linuxMount.input, []);
      const replaced = editing;
      windowsRoot.setError('');
      linuxMount.setError('');
      setPending(true, 'Saving the mapping…');
      if (replaced === null) request('mapping-add', root, mount);
      else request('mapping-update', replaced, root, mount);
    }

    function removeMapping(entry) {
      if (pending) return;
      setPending(true, 'Removing the mapping…');
      request('mapping-remove', entry.windowsRoot);
    }

    function clearMappings() {
      if (pending) return;
      setPending(true, 'Clearing the mappings…');
      request('mappings-clear');
    }

    onUserClick(save, saveMapping);
    onUserClick(clear, () => {
      if (!pending) confirmation.open('The saved mappings can’t be used. This deletes all of them from this computer. Your files stay as they are.');
    });
    for (const input of [windowsRoot.input, linuxMount.input]) {
      apply(addEventListener, input, ['keydown', (event) => {
        if (event.isTrusted && apply(readKey, event, []) === 'Enter') saveMapping();
      }]);
    }
    cancel.addEventListener('click', () => {
      if (pending) return;
      edit(null);
      answer.say('');
      heading.focus({ preventScroll: true });
    });

    function createEntryRow(entry) {
      const change = createButton('Edit');
      const remove = createButton('Remove', 'danger');
      for (const [button, label] of [[change, 'Edit'], [remove, 'Remove']]) {
        button.classList.add('button-small');
        button.setAttribute('aria-label', `${label} mapping for ${entry.windowsRoot}`);
      }
      change.addEventListener('click', () => {
        if (pending) return;
        edit(entry);
        answer.say('');
        windowsRoot.input.focus();
      });
      onUserClick(remove, () => removeMapping(entry));
      const content = [createCode(entry.windowsRoot), ' → ', createCode(entry.linuxMount)];
      return createListItem(content, change, remove);
    }

    function update(view) {
      const received = copyEntries(view.entries, 'windowsRoot', 'linuxMount');
      if (!sameEntries(received, entries, 'windowsRoot', 'linuxMount')) {
        entries = received;
        list.replaceChildren();
        for (let index = 0; index < received.length; index += 1) {
          list.append(createEntryRow(received[index]));
        }
      }
      const unusableText = asText(view.problem);
      none.textContent = 'No mappings yet.';
      none.hidden = Boolean(entries.length || unusableText);
      list.hidden = !entries.length;
      unusable.hidden = !unusableText;
      problem.textContent = unusableText;
      form.hidden = Boolean(unusableText);
      const { result } = view;
      if (!result || !pending) {
        // New rows of a refresh have to match the rest of the section.
        if (pending) setBusy(element, true, element.querySelectorAll('button'));
        return;
      }

      setPending(false);
      const ok = result.ok === true;
      const text = asText(result.text);
      const invalid = ok ? null : fields[asText(result.field)];
      if (invalid) {
        // The input itself says what is wrong, and an alert reads it out.
        answer.say('');
        invalid.setError(text);
        invalid.input.focus();
        return;
      }
      answer.say(text, ok);
      if (!ok) return;
      edit(null);
      if (!unusableText) heading.focus({ preventScroll: true });
    }
    edit(null);
    return { element, confirmation, update };
  }

  /** Keeps the rows of `list` in line with entries of the texts `server` and `folder`. */
  function createRows(list, createEntryRow) {
    // Like in [`copyEntries`], and never given to a function that the page can replace.
    let rows = { __proto__: null, length: 0 };
    return (entries) => {
      const next = { __proto__: null, length: 0 };
      for (let index = 0; index < entries.length; index += 1) {
        const { server, folder } = entries[index];
        let row = null;
        for (let other = 0; other < rows.length; other += 1) {
          if (rows[other].server === server && rows[other].folder === folder) row = rows[other];
        }
        next[index] = row ?? { __proto__: null, server, folder, element: createEntryRow(server, folder) };
        next.length += 1;
      }
      for (let index = 0; index < rows.length; index += 1) {
        let kept = false;
        for (let other = 0; other < next.length; other += 1) kept ||= next[other] === rows[index];
        if (!kept) rows[index].element.remove();
      }
      // A row that is in its place already isn't touched, because that would drop the focus.
      for (let index = 0; index < next.length; index += 1) {
        const { element } = next[index];
        if (list.children[index] !== element) list.insertBefore(element, list.children[index] ?? null);
      }
      rows = next;
    };
  }

  /**
   * What the user allowed Social Poster. It can only be withdrawn here. `summary` is for the
   * settings page and `element` is the page that `onManage` opens from there.
   */
  function createTrustPage({ onManage, onBack }) {
    const count = create('span', {}, 'Loading…');
    const manage = createButton('Manage permissions');
    onUserClick(manage, onManage);
    const summary = createSection(
      PERMISSIONS_TITLE,
      createText('Manage which CreatorCrate servers and local project folders Social Poster may use without asking again.'),
      createRow('Saved permissions', count),
      createActions(manage),
    );

    const back = createButton('Back to Companion Settings');
    back.classList.add('page-heading-lead');
    back.addEventListener('click', onBack);
    const heading = create('h2', { tabindex: '-1', style: 'margin: 0 0 0.5rem' }, PERMISSIONS_TITLE);
    const createPoint = (name, text) => create('p', {}, create('strong', {}, name), ` ${text}`);
    const explanation = create(
      'div',
      { class: 'panel panel--info' },
      heading,
      create('p', {}, 'Social Poster asks for your approval before it connects to a CreatorCrate server, and before it reads original files directly from a folder on this computer instead of downloading temporary copies. What you approved is listed here, so that it doesn’t have to ask again.'),
      createPoint('Why are there entries already?', 'They come from approvals you gave earlier. On Windows, this includes the servers and folders that you had approved in the older Windows helper. Companion took them over once.'),
      createPoint('What does a folder cover?', 'Everything inside it. Trusting your main projects folder covers all projects in it, but only for the server it is listed with.'),
      createPoint('What happens if I remove a server?', 'Social Poster asks again the next time that server is used. The folders trusted for that server are removed too.'),
      createPoint('What happens if I remove a folder?', 'Social Poster no longer reads original files from it directly. It asks again, or downloads temporary copies instead. Your files stay as they are.'),
    );
    const problem = create('p', { style: 'margin: 0' });
    const clear = createButton('Clear permissions', 'danger');
    clear.setAttribute('aria-haspopup', 'dialog');
    const unusable = create('div', { class: 'error-summary', style: 'margin: 0' }, problem, createActions(clear));
    const answer = createAnswer();
    answer.element.style.flex = '1 1 16rem';
    const noServers = createText('Loading…');
    const serverList = createList();
    const servers = createSection('Trusted servers', noServers, serverList);
    const noFolders = createText('Loading…');
    const folderList = createList();
    const folders = createSection('Trusted local folders', noFolders, folderList);
    const element = create(
      'div',
      { class: 'settings-content settings-open-locally-content' },
      create('header', { class: 'page-heading', style: 'margin: 0; align-items: center' }, back, answer.element),
      explanation,
      unusable,
      servers.element,
      folders.element,
    );
    unusable.hidden = true;

    /** Null, or the heading of the list that is being changed. */
    let pending = null;
    const confirmation = createConfirmation({
      id: 'companion-social-trust',
      title: 'Clear all Social Poster permissions?',
      confirmLabel: 'Clear permissions',
      opener: clear,
      onConfirm: clearPermissions,
    });
    const removals = () => element.querySelectorAll('.button-danger');

    function setPending(value, text) {
      pending = value;
      setBusy(element, value !== null, removals());
      if (value) answer.say(text);
    }

    // The parameters are texts that belong to one row, so a later message can't change them.
    function removeServer(server) {
      if (pending) return;
      setPending(servers.heading, 'Removing the server…');
      request('social-server-remove', server);
    }

    function removeFolder(server, folder) {
      if (pending) return;
      setPending(folders.heading, 'Removing the folder…');
      request('social-folder-remove', server, folder);
    }

    function clearPermissions() {
      if (pending) return;
      setPending(heading, 'Clearing the permissions…');
      request('social-trust-clear');
    }

    onUserClick(clear, () => {
      if (!pending) confirmation.open('The saved permissions can’t be used. This deletes all of them from this computer. Social Poster then asks again. Your files stay as they are.');
    });

    function createRemove(label) {
      const remove = createButton('Remove', 'danger');
      remove.classList.add('button-small');
      remove.setAttribute('aria-label', label);
      return remove;
    }

    const showServers = createRows(serverList, (server) => {
      const remove = createRemove(`Remove server ${server}`);
      onUserClick(remove, () => removeServer(server));
      return createListItem([createCode(server)], remove);
    });
    const showFolders = createRows(folderList, (server, folder) => {
      const remove = createRemove(`Remove folder ${folder} for ${server}`);
      onUserClick(remove, () => removeFolder(server, folder));
      return createListItem([createCode(folder), ' for ', createCode(server)], remove);
    });

    /** Like [`copyEntries`], but the message has only one text for each server. */
    function copyServers(received) {
      const copies = { __proto__: null, length: 0 };
      if (!isArray(received)) return copies;
      for (let index = 0; index < received.length; index += 1) {
        const server = asText(received[index]);
        if (server) {
          copies[copies.length] = { __proto__: null, server, folder: '' };
          copies.length += 1;
        }
      }
      return copies;
    }

    const counted = (number, name) => `${number} trusted ${name}${number === 1 ? '' : 's'}`;

    function update(view) {
      const knownServers = copyServers(view.servers);
      const knownFolders = copyEntries(view.folders, 'server', 'folder');
      showServers(knownServers);
      showFolders(knownFolders);
      const unusableText = asText(view.problem);
      noServers.textContent = 'No trusted servers yet. Social Poster asks when you open the first post from a server.';
      noServers.hidden = knownServers.length > 0;
      serverList.hidden = !knownServers.length;
      noFolders.textContent = 'No trusted folders yet. Social Poster asks when the files of a post are on this computer.';
      noFolders.hidden = knownFolders.length > 0;
      folderList.hidden = !knownFolders.length;
      unusable.hidden = !unusableText;
      problem.textContent = unusableText;
      servers.element.hidden = Boolean(unusableText);
      folders.element.hidden = Boolean(unusableText);
      if (unusableText) count.textContent = 'Can’t be read';
      else if (!knownServers.length && !knownFolders.length) count.textContent = 'No saved permissions yet';
      else count.textContent = `${counted(knownServers.length, 'server')}, ${counted(knownFolders.length, 'folder')}`;
      const { result } = view;
      if (!result || !pending) {
        // New rows of a refresh have to match the rest.
        if (pending) setBusy(element, true, removals());
        return;
      }
      const target = pending;
      setPending(null);
      answer.say(asText(result.text), result.ok === true);
      // The button that had the focus is gone, and maybe the list as well.
      (target.parentNode.hidden ? heading : target).focus({ preventScroll: true });
    }
    return { summary: summary.element, element, heading, manage, confirmation, update };
  }

  function createContent(back) {
    const answer = createAnswer();
    const reset = create('button', {
      type: 'button',
      class: 'button button-danger',
      'aria-describedby': 'companion-reset-hint',
      'aria-haspopup': 'dialog',
    }, 'Reset app');
    const connection = createSection(
      'Connection',
      createRow('CreatorCrate install URL', createCode(origin)),
      createRow('Companion version', createCode(version)),
    );
    const handler = createHandlerSection({
      id: 'companion-handler',
      title: 'Open locally handler',
      links: 'Open locally',
      scheme: 'creatorcrate-open://',
      action: 'handler-register',
    });
    const socialHandler = createHandlerSection({
      id: 'companion-social-handler',
      title: 'Social Poster handler',
      links: 'Social Poster',
      scheme: 'creatorcrate-social://',
      action: 'social-handler-register',
    });
    const socialTrust = createTrustPage({ onManage: openPermissions, onBack: close });
    const mappings = offersMappings ? createMappingsSection() : null;
    const savedLogin = createLoginSection();
    const cleared = `the saved install URL, any login saved in ${passwordStorage}${mappings ? ', the folder mappings' : ''}, Social Poster’s permissions and downloads, and Companion’s sign-in, cookies and cache for CreatorCrate`;
    const confirmation = createConfirmation({
      id: 'companion-reset',
      title: 'Reset Companion?',
      confirmLabel: 'Confirm reset',
      opener: reset,
      onConfirm: startReset,
    });
    reset.addEventListener('click', () => {
      if (view.resetting) return;
      confirmation.open(
        `This removes ${cleared} from this computer. Companion also tries to sign you out on the server.`,
        'Data on the server and your original project files stay as they are.',
      );
    });
    const settings = create(
      'div',
      {},
      create(
        'div',
        { class: 'settings-content settings-open-locally-content' },
        connection.element,
        savedLogin.element,
        handler.element,
        ...(mappings ? [mappings.element] : []),
        socialHandler.element,
        socialTrust.summary,
        create(
          'div',
          // The grid already spaces the sections.
          { class: 'destructive-section', style: 'margin-top: 0' },
          create('h2', {}, 'Reset app'),
          create(
            'p',
            { id: 'companion-reset-hint' },
            `Disconnects Companion from CreatorCrate and starts over with setup. This removes ${cleared} from this computer, and tries to sign you out on the server. Data on the server and your original project files stay as they are.`,
          ),
          reset,
          answer.element,
        ),
      ),
    );
    // Both stay up to date, and one of them is hidden.
    const pages = { __proto__: null, settings, permissions: socialTrust.element };
    const element = create(
      'div',
      { class: 'settings-layout', 'data-companion-settings': '' },
      settings,
      socialTrust.element,
    );
    if (back) {
      // Without CreatorCrate's sidebar and header.
      element.style.width = '100%';
      element.style.maxWidth = '40rem';
      settings.prepend(
        create('header', { class: 'page-heading' }, back),
        create('h1', {}, TITLE),
      );
    }
    const sections = [savedLogin, handler, mappings, socialHandler, socialTrust];
    const confirmations = sections.flatMap((it) => (it ? [it.confirmation] : []));
    confirmations.push(confirmation);
    return { element, pages, reset, say: answer.say, savedLogin, handler, mappings, socialHandler, socialTrust, confirmations };
  }

  /** A dialog that only the user can confirm. `opener` gets the focus back. */
  function createConfirmation({ id, title, confirmLabel, opener, onConfirm }) {
    const cancel = create('button', { type: 'button', class: 'button button-secondary', autofocus: '' }, 'Cancel');
    const confirm = createButton(confirmLabel, 'danger');
    const text = create('div', { id: `${id}-text` });
    const dialog = create(
      'dialog',
      {
        class: 'app-dialog app-dialog--utility app-confirmation-dialog',
        role: 'alertdialog',
        'aria-modal': 'true',
        'aria-labelledby': `${id}-title`,
        'aria-describedby': `${id}-text`,
      },
      create(
        'div',
        { class: 'app-dialog-card', role: 'document' },
        create('header', { class: 'app-dialog-header' }, create('h2', { id: `${id}-title` }, title)),
        text,
        create('footer', { class: 'app-dialog-footer', style: 'margin-top: 1rem' }, cancel, confirm),
      ),
    );

    function openDialog(...paragraphs) {
      text.replaceChildren(...paragraphs.map((it) => create('p', { class: 'app-dialog-description' }, it)));
      dialog.showModal();
      document.body.classList.add('app-dialog-open');
      cancel.focus();
    }

    function closeDialog() {
      if (!dialog.open) return;
      dialog.close();
      document.body.classList.remove('app-dialog-open');
      opener.focus();
    }

    cancel.addEventListener('click', closeDialog);
    onUserClick(confirm, () => {
      if (!dialog.open) return;
      closeDialog();
      onConfirm();
    });
    dialog.addEventListener('cancel', (event) => {
      event.preventDefault();
      closeDialog();
    });
    dialog.addEventListener('keydown', (event) => {
      if (event.key !== 'Tab') return;
      event.preventDefault();
      (document.activeElement === cancel ? confirm : cancel).focus();
    });
    return { dialog, open: openDialog, close: closeDialog };
  }

  /** `page` is from [`wantedPage`]. */
  function show(page) {
    const main = document.getElementById('main-content');
    if (view || !main) return;
    contentAddress = address();
    const hasShell = Boolean(document.querySelector('.app-sidebar'));
    let back = null;
    if (!hasShell) {
      back = create(
        'button',
        { type: 'button', class: 'button button-secondary page-heading-lead' },
        window.location.pathname === '/login' ? 'Back to Sign in' : 'Back',
      );
      back.addEventListener('click', close);
    }
    const content = createContent(back);
    const undo = [];
    const setText = (selector, value) => {
      for (const element of document.querySelectorAll(selector)) {
        const before = element.textContent;
        element.textContent = value;
        undo.push(() => {
          if (element.textContent === value) element.textContent = before;
        });
      }
    };

    const { scrollX, scrollY } = window;
    const focused = document.activeElement;
    undo.push(() => {
      window.scrollTo({ left: scrollX, top: scrollY, behavior: 'instant' });
      // Focus in the sidebar would keep it open.
      (main.contains(focused) ? focused : main).focus({ preventScroll: true });
    });

    // The page's own content stays in the document with its state. An inline style doesn't
    // get in the way of scripts that show and hide parts of it with `hidden`.
    const hidden = new Map();
    const hideContent = () => {
      for (const child of main.children) {
        if (child === content.element || hidden.has(child)) continue;
        const { style } = child;
        hidden.set(child, [style.getPropertyValue('display'), style.getPropertyPriority('display')]);
        style.setProperty('display', 'none', 'important');
      }
    };
    undo.push(() => {
      for (const [child, [display, priority]] of hidden) {
        child.style.removeProperty('display');
        if (display) child.style.setProperty('display', display, priority);
        if (!child.getAttribute('style')) child.removeAttribute('style');
      }
    });

    // Page classes carry the layout of the content that is hidden now.
    const classes = document.body.classList;
    const pageClasses = [...classes].filter((name) => name.endsWith('-page'));
    classes.remove(...pageClasses);
    classes.add('settings-page');
    undo.push(() => {
      classes.remove('settings-page');
      classes.add(...pageClasses);
    });

    for (const [selector, prefix] of [[DESKTOP_MENU, 'app-nav'], [MOBILE_MENU, 'mobile-nav']]) {
      const active = `${prefix}-item--active`;
      for (const item of document.querySelectorAll(`.${active}`)) {
        item.classList.remove(active);
        undo.push(() => item.classList.add(active));
      }
      for (const link of document.querySelectorAll(`.${prefix} [aria-current="page"]`)) {
        link.removeAttribute('aria-current');
        undo.push(() => link.setAttribute('aria-current', 'page'));
      }
      const entry = document.querySelector(`${selector} [data-nav-key="${KEY}"]`);
      const item = entry?.closest(`.${prefix}-item`);
      entry?.setAttribute('aria-current', 'page');
      item?.classList.add(active);
      undo.push(() => {
        entry?.removeAttribute('aria-current');
        item?.classList.remove(active);
      });
    }

    const { title } = document;
    undo.push(() => { document.title = title; });
    if (hasShell) setText('.app-section-title, .mobile-nav-section', `Settings — ${TITLE}`);

    view = { ...content, main, undo, hideContent, scrollY: 0, resetting: false, closing: false };
    showPage(page);
    main.append(content.element);
    hideContent();
    document.body.append(...content.confirmations.map((it) => it.dialog));
    window.scrollTo({ top: 0, behavior: 'instant' });
    main.focus({ preventScroll: true });
    schedule();
    // Only reads. While the page is still loading, a request could end that.
    if (document.readyState === 'complete') request('refresh');
    else apply(addEventListener, window, ['load', refreshWhenLoaded, { once: true }]);
  }

  function refreshWhenLoaded() {
    if (view) request('refresh');
  }

  function showPage(page) {
    view.page = page;
    view.closing = false;
    view.pages.settings.hidden = page !== 'settings';
    view.pages.permissions.hidden = page !== 'permissions';
    const place = page === 'permissions' ? `${TITLE} — ${PERMISSIONS_TITLE}` : TITLE;
    document.title = `CreatorCrate — Settings — ${place}`;
  }

  /** Changes between the two pages, once the address has changed. */
  function switchPage(page) {
    if (openConfirmation()) openConfirmation().close();
    if (page === 'permissions') view.scrollY = window.scrollY;
    showPage(page);
    window.scrollTo({ top: page === 'permissions' ? 0 : view.scrollY, behavior: 'instant' });
    const { heading, manage } = view.socialTrust;
    // Back to the button that led there, which may be out of sight after a reload.
    if (page === 'permissions') heading.focus({ preventScroll: true });
    else manage.focus();
  }

  function openPermissions() {
    if (view.page !== 'settings' || view.closing || view.resetting) return;
    window.history.pushState({ [KEY]: true }, '', PERMISSIONS_HASH);
    switchPage('permissions');
    // A Social Poster window may have changed them since.
    if (document.readyState === 'complete') request('refresh');
  }

  const openConfirmation = () => view?.confirmations.find((it) => it.dialog.open);

  function hide() {
    const { element, confirmations, undo } = view;
    if (openConfirmation()) document.body.classList.remove('app-dialog-open');
    view = null;
    for (const { dialog } of confirmations) dialog.remove();
    element.remove();
    for (const revert of undo.reverse()) revert();
    schedule();
  }

  /** Opens the page for the user, who can then go back to where they were. */
  function open() {
    if (!started) {
      openAtStart = true;
      return;
    }
    // A dialog of the page would cover the settings, and may hold unsaved input.
    if (document.querySelector('dialog:modal')) return;
    const menu = document.querySelector('details.mobile-nav');
    if (menu) menu.open = false;
    if (view?.page === 'permissions') {
      close();
    } else if (view) {
      view.main.focus({ preventScroll: true });
    } else if (document.getElementById('main-content')) {
      // Changing `location.hash` instead would send `popstate`.
      window.history.pushState({ [KEY]: true }, '', HASH);
      show('settings');
    } else {
      // Not a page of CreatorCrate's layout, for example an image.
      window.location.assign(`/${HASH}`);
    }
  }

  /** Goes back from the permissions to the settings, or from there to CreatorCrate's page. */
  function close() {
    if (!view || view.closing || view.resetting) return;
    if (window.history.state?.[KEY]) {
      // `popstate` hides the page or changes to the other.
      view.closing = true;
      window.history.back();
      return;
    }
    if (view.page === 'permissions') {
      window.history.replaceState(null, '', HASH);
      switchPage('settings');
      return;
    }
    if (window.location.hash === HASH) window.history.replaceState(null, '', address());
    hide();
  }

  function startReset() {
    if (view.resetting) return;
    view.resetting = true;
    // Disabling the button would drop keyboard focus.
    view.reset.setAttribute('aria-disabled', 'true');
    view.say('Resetting Companion…');
    showOffer(null);
    // Signing out blocks the page, so the text has to be on screen before that.
    apply(defer, window, [requestReset, 100]);
  }

  function requestReset() {
    request('reset');
  }

  function resetFailed(message) {
    if (!view) return;
    view.resetting = false;
    view.reset.removeAttribute('aria-disabled');
    view.say(message, false);
    showOffer(null);
  }

  // ---- Notices

  /** Holds the notices, one below the other, while there are any. */
  let notices = null;

  /**
   * A notice on top of everything. It doesn't move the page, which may hold unsaved input, and
   * leaves the focus where it is.
   */
  function createNotice({ label, role, variant }, ...children) {
    const element = create(
      'div',
      {
        role,
        'aria-label': label,
        'data-companion-notice': '',
        style: 'color: var(--text); background: var(--bg); border-radius: 0 var(--radius-lg) var(--radius-lg) 0; box-shadow: 0 0.5rem 2rem rgb(0 0 0 / 0.5); pointer-events: auto',
      },
      create(
        'div',
        { class: `notice notice--${variant}`, style: 'display: flex; flex-wrap: wrap; align-items: flex-start; gap: 0.75rem 1rem; margin: 0' },
        ...children,
      ),
    );
    // Where the user was before going to the notice.
    let before = null;
    element.addEventListener('focusin', ({ relatedTarget }) => {
      if (!element.contains(relatedTarget)) before = relatedTarget;
    });
    function open() {
      notices ??= create('div', {
        popover: 'manual',
        style: 'position: fixed; inset: 1rem 1rem auto; width: auto; max-width: 44rem; height: auto; margin: 0 auto; padding: 0; border: 0; overflow: visible; background: none; z-index: 2147483647; pointer-events: none; display: flex; flex-direction: column; gap: 0.75rem',
      });
      // Moving it would drop the focus.
      if (element.parentNode !== notices) notices.append(element);
      placeNotices();
    }
    function close() {
      const focused = element.contains(document.activeElement);
      element.remove();
      if (notices && !notices.childElementCount) {
        notices.remove();
        notices = null;
      }
      if (!focused) return;
      const target = before?.isConnected ? before : document.getElementById('main-content');
      target?.focus({ preventScroll: true });
    }
    return { element, open, close };
  }

  /** Everything outside an open dialog is out of the user's reach. */
  function placeNotices() {
    if (!notices) return;
    const dialog = [...document.querySelectorAll('dialog:modal')].at(-1);
    const parent = dialog ?? document.body;
    if (notices.parentNode === parent) return;
    parent.prepend(notices);
    // Without it the fixed position still shows the notices.
    notices.showPopover?.();
    dialog?.addEventListener('close', placeNotices, { once: true });
  }

  const createNoticeText = (attributes = {}) => create('div', { style: 'flex: 1 1 16rem; min-width: 0; overflow-wrap: anywhere', ...attributes });

  /** Changes what a notice says. New elements, so that the same text is read out again. */
  function setNoticeText(element, title, text) {
    element.replaceChildren(
      create('p', {}, create('strong', {}, title)),
      create('p', { style: 'margin-top: 0.25rem' }, text),
    );
  }

  function createSmallButton(label, kind) {
    const button = createButton(label, kind);
    button.classList.add('button-small');
    button.style.flex = 'none';
    return button;
  }

  // ---- Saved login

  /** What Companion last said about the saved login, from [`copyLogin`], or null. */
  let login = null;
  /** The question whether to save a login, while it is shown. */
  let question = null;
  /** What the user answered and Companion hasn't done yet: `accept`, `dismiss` or null. */
  let answering = null;

  // Title, text, what saves the login, and what is said afterwards.
  const OFFERS = {
    __proto__: null,
    save: [
      'Save this login?',
      `Companion can save the login you just used for ${origin} in ${passwordStorage} on this computer, and then sign you in with it.`,
      'Save login',
      'Login saved',
      'Companion signs you in with it from now on. You can remove it in Companion Settings.',
    ],
    update: [
      'Update the saved login?',
      `You signed in to ${origin} with a different login than the one that is saved. Companion can replace the saved one in ${passwordStorage}.`,
      'Update saved login',
      'Saved login updated',
      'Companion signs you in with the new login from now on.',
    ],
  };

  /** A copy that the page can't change afterwards. It never contains the login. */
  function copyLogin(received) {
    const offer = received.pendingOffer;
    const vault = received.vaultStatus;
    return {
      __proto__: null,
      eligible: received.httpsEligible === true,
      saved: received.hasSavedLogin === true,
      offer: typeof offer === 'string' && hasOwn(OFFERS, offer) ? offer : '',
      paused: received.autoLoginPaused === true,
      vault: asText(vault),
      error: asText(received.lastError),
    };
  }

  /** How something went that the user asked for, copied like the above, or null. */
  function copyResult(received) {
    if (!received) return null;
    return {
      __proto__: null,
      action: asText(received.action),
      ok: received.ok === true,
      text: asText(received.text),
    };
  }

  function savedLoginChanged(detail) {
    login = copyLogin(detail);
    const result = copyResult(detail.result);
    showOffer(result);
    view?.savedLogin.update(result);
  }

  function createQuestion(kind) {
    const texts = OFFERS[kind];
    // Outside its settings and dialogs, CreatorCrate's primary buttons turn dark on hover
    // while their text stays dark.
    const accept = createSmallButton(texts[2]);
    accept.style.borderColor = 'var(--accent)';
    accept.style.fontWeight = '600';
    const dismiss = createSmallButton('Not now');
    // Politely, because the user is doing something else.
    const text = create('div', { role: 'status' });
    const progress = create('p', { role: 'status' });
    const error = create('div', { role: 'alert', class: 'field-error-message' });
    const column = createNoticeText();
    column.append(text, progress, error);
    const buttons = create('div', { style: 'display: flex; flex-wrap: wrap; gap: 0.5rem' }, accept, dismiss);
    const notice = createNotice({ label: texts[2], role: 'region', variant: 'info' }, column, buttons);
    onUserClick(accept, () => startAccept(kind));
    onUserClick(dismiss, () => startDismiss(kind));
    notice.open();
    setNoticeText(text, texts[0], texts[1]);

    function update(problem) {
      setBusy(notice.element, answering !== null, [accept, dismiss]);
      progress.textContent = answering === 'accept' ? 'Saving the login…' : '';
      if (error.textContent !== problem) error.textContent = problem;
    }
    return { kind, notice, update };
  }

  // `seen` is the offer that the button was made for. Companion refuses if there is another
  // one by now.
  function startAccept(seen) {
    if (answering) return;
    answering = 'accept';
    question?.update('');
    request('login-accept', seen);
  }

  function startDismiss(seen) {
    if (answering) return;
    answering = 'dismiss';
    question?.update('');
    request('login-dismiss', seen);
  }

  function closeQuestion() {
    const closed = question;
    question = null;
    closed?.notice.close();
  }

  /** Shows, updates or removes the question. `result` is from [`copyResult`]. */
  function showOffer(result) {
    if (!started) return;
    // The user has something else to do on the login page and during a reset.
    if (!login?.eligible || window.location.pathname === '/login' || view?.resetting) {
      closeQuestion();
      return;
    }
    const answered = result !== null && result.action === answering;
    if (answered) answering = null;
    // The answer says what became of an offer that is gone.
    if (!login.offer && answering) return;
    const seen = question?.kind;
    if (!login.offer || (seen && seen !== login.offer)) closeQuestion();
    if (login.offer) {
      question ??= createQuestion(login.offer);
      const failed = answered && !result.ok ? result.text : login.error;
      question.update(failed && !answering ? `The login isn’t saved. ${failed}` : '');
    } else if (answered && !(result.ok && result.action === 'dismiss')) {
      const texts = OFFERS[seen ?? 'save'];
      if (result.ok) showAnswer('success', texts[3], texts[4]);
      else showAnswer('error', 'The login isn’t saved', result.text);
    }
  }

  /** Says how it went, until the user closes it or, if all is well, for a few seconds. */
  function showAnswer(variant, title, text) {
    const content = createNoticeText({ role: variant === 'error' ? 'alert' : 'status' });
    const dismiss = createSmallButton('Dismiss');
    dismiss.setAttribute('aria-label', `Dismiss ${title}`);
    const notice = createNotice({ label: 'Saved login', role: 'region', variant }, content, dismiss);
    dismiss.addEventListener('click', notice.close);
    notice.open();
    setNoticeText(content, title, text);
    if (variant === 'success') apply(defer, window, [notice.close, 8000]);
  }

  // Badge, its color and what it means. From most to least important.
  function describeLogin() {
    const byHand = 'You can still sign in by hand as usual.';
    if (!login) return ['Checking…', 'neutral', ''];
    if (!login.eligible) {
      return ['Needs https://', 'neutral', 'Companion saves a login only for a CreatorCrate address that begins with https://. Yours begins with http://, so nothing is saved. Signing in by hand works as usual.'];
    }
    if (login.vault === 'locked') {
      return ['Locked', 'warning', `Companion can’t save or use a login, because ${passwordStorage} is locked. Unlock it to use a saved login. ${byHand}`];
    }
    if (login.vault === 'unavailable') {
      return ['Not available', 'warning', `Companion can’t save or use a login, because ${passwordStorage} isn’t available. ${byHand}`];
    }
    if (login.saved && login.paused) {
      return ['Paused', 'warning', `A login for ${origin} is saved in ${passwordStorage}. Automatic sign-in is paused because you signed out or tried to remove this login. It resumes after you sign in by hand.`];
    }
    if (login.saved) {
      return ['Saved', 'success', `A login for ${origin} is saved in ${passwordStorage}. Companion uses it when CreatorCrate asks you to sign in.`];
    }
    if (!login.vault) return ['Checking…', 'neutral', ''];
    return ['Not saved', 'neutral', login.offer
      ? 'No login is saved yet. Companion can save the one you just used: answer the question at the top of the window.'
      : 'No login is saved yet. Companion offers to save it after your next successful sign-in.'];
  }

  function createLoginSection() {
    const badge = create('span', {});
    const explanation = createText();
    const update = createText('Companion can also replace it with the login you just used: answer the question at the top of the window.');
    const problem = create('div', { class: 'error-summary', style: 'margin: 0' });
    const forget = createButton('Forget saved login', 'danger');
    forget.setAttribute('aria-haspopup', 'dialog');
    const actions = createActions(forget);
    const answer = createAnswer();
    const { element, heading } = createSection(
      'Saved login',
      createRow('Status', badge),
      explanation,
      update,
      problem,
      actions,
      answer.element,
    );
    let pending = false;
    const confirmation = createConfirmation({
      id: 'companion-forget-login',
      title: 'Forget saved login?',
      confirmLabel: 'Forget saved login',
      opener: forget,
      onConfirm: startForget,
    });

    function setPending(value) {
      pending = value;
      setBusy(element, value, [forget]);
    }

    function startForget() {
      if (pending) return;
      setPending(true);
      answer.say('Removing the saved login…');
      request('login-forget');
    }

    onUserClick(forget, () => {
      if (!pending) confirmation.open(`This deletes the login for ${origin} from ${passwordStorage}. You then sign in by hand. Your CreatorCrate account doesn’t change.`);
    });

    /** `result` is from [`copyResult`]. */
    function show(result) {
      const state = describeLogin();
      badge.textContent = state[0];
      badge.className = `status-badge status-badge--${state[1]}`;
      explanation.textContent = state[2];
      explanation.hidden = !state[2];
      update.hidden = login?.offer !== 'update';
      const removable = Boolean(login?.eligible && login.saved);
      const focused = document.activeElement === forget;
      actions.hidden = !removable;
      if (!removable) {
        if (confirmation.dialog.open) confirmation.close();
        if (focused) heading.focus({ preventScroll: true });
      }
      const answered = pending && result?.action === 'forget';
      if (answered) {
        setPending(false);
        if (result.ok) answer.say('Saved login removed.');
        else answer.say(`The saved login isn’t removed. ${result.text}`, false);
      }
      // What was just answered, and what the badge says, isn't repeated.
      const known = !login?.error || (answered && !result.ok) || login.vault !== 'available';
      problem.hidden = known;
      problem.textContent = known ? '' : login.error;
    }
    show(null);
    return { element, confirmation, update: show };
  }

  // ---- Failed links

  /** What tells the user that a link didn't work, or null. There is never more than one. */
  let banner = null;

  function createBanner() {
    const text = createNoticeText({ style: 'flex: 1 1 0; min-width: 0; overflow-wrap: anywhere' });
    const dismiss = createSmallButton('Dismiss');
    dismiss.setAttribute('aria-label', 'Dismiss Open locally error');
    const notice = createNotice({ label: 'Open locally error', role: 'alert', variant: 'error' }, text, dismiss);
    dismiss.addEventListener('click', () => {
      banner = null;
      notice.close();
    });
    return { notice, text };
  }

  let failedAtStart = null;
  function linkFailed(message) {
    if (!started) {
      failedAtStart = message;
      return;
    }
    banner ??= createBanner();
    setNoticeText(banner.text, 'Open locally didn’t work', message);
    banner.notice.open();
  }

  // ---- Messages from Companion

  window.addEventListener(channel, ({ detail }) => {
    switch (detail.type) {
      case 'open': return open();
      case 'resetFailed': return resetFailed(asText(detail.message));
      case 'handler': return view?.handler.update(detail);
      case 'mappings': return view?.mappings?.update(detail);
      case 'socialHandler': return view?.socialHandler.update(detail);
      case 'socialTrust': return view?.socialTrust.update(detail);
      case 'savedLogin': return savedLoginChanged(detail);
      case 'linkFailed': return linkFailed(asText(detail.message));
      default: return undefined;
    }
  });

  window.addEventListener('popstate', (event) => {
    const wanted = wantedPage();
    if (wanted === (view?.page ?? null)) return;
    // Only this page has changed. CreatorCrate would load the list below it again.
    if (address() === contentAddress) event.stopImmediatePropagation();
    if (!wanted) hide();
    else if (view) switchPage(wanted);
    else show(wanted);
  }, true);

  window.addEventListener('keydown', (event) => {
    if (!view || event.key !== 'Escape' || event.isComposing) return;
    const modal = document.querySelector('dialog:modal');
    const confirmation = openConfirmation();
    if (modal && modal !== confirmation?.dialog) return;
    event.preventDefault();
    event.stopImmediatePropagation();
    if (confirmation) confirmation.close();
    // One long key press must not close the dialog and then the page.
    else if (!event.repeat) close();
  }, true);

  // ---- Page life cycle

  function update() {
    const desktopMenu = addEntry(DESKTOP_MENU, 'app-nav');
    if (desktopMenu) fitMenu(desktopMenu);
    addEntry(MOBILE_MENU, 'mobile-nav');
    // CreatorCrate may have refreshed parts of its page, maybe with a dialog in them.
    view?.hideContent();
    if (notices && !notices.isConnected) placeNotices();
  }

  let scheduled = false;
  function schedule() {
    if (scheduled) return;
    scheduled = true;
    requestAnimationFrame(() => {
      scheduled = false;
      update();
    });
  }

  const textSize = new ResizeObserver(schedule);

  let started = false;
  let openAtStart = false;
  function start() {
    started = true;
    update();
    // The menu opens and closes on hover, on focus, and while these attributes carry its
    // state over from the previous page.
    for (const type of ['pointerover', 'pointerout', 'focusin', 'focusout', 'transitionrun']) {
      document.addEventListener(type, (event) => {
        if (event.target instanceof Element && event.target.closest('.app-sidebar')) schedule();
      });
    }
    new MutationObserver(schedule).observe(document.documentElement, {
      childList: true,
      subtree: true,
      attributeFilter: ['data-shell-navigation-continuity', 'data-shell-navigation-submenu'],
    });
    document.addEventListener('click', (event) => {
      if (!view || !(event.target instanceof Element) || !event.target.closest('.skip-link')) return;
      // Following it would replace the hash, which closes the settings.
      event.preventDefault();
      view.main.focus();
    });

    if (wantedPage()) {
      // Reloaded, or reached through the history. A redirect to the login page keeps the
      // hash, but the user has to see the login form there.
      if (document.querySelector('.app-sidebar')) show(wantedPage());
      else window.history.replaceState(null, '', address());
    }
    if (openAtStart) open();
    if (failedAtStart) linkFailed(failedAtStart);
    showOffer(null);
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', start, { once: true });
  } else {
    start();
  }
}
