// Adds "Companion Settings" to CreatorCrate: an entry in both settings menus and the page it
// opens, which takes the place of the current page's content. Also tells the user when an
// Open locally link didn't work.
//
// Runs in strict mode in every document of `main` before the page's own scripts, and in
// subframes on Windows. The page gets no access to Companion. What the user asks for only
// starts a navigation to a reserved address with `secret` in it, which Companion cancels.
// Companion in turn sends the event `channel`.
({ origin, version, channel, secret, offersMappings }) => {
  if (window !== window.top) return;
  if (window.location.origin !== origin) return;

  const KEY = 'companion-settings';
  const TITLE = 'Companion Settings';
  // The address stays that of the page below, so that reloading it works.
  const HASH = '#companion-settings';
  const DESKTOP_MENU = '.app-nav-link[data-nav-key="settings"] + .app-nav-children';
  const MOBILE_MENU = '.mobile-nav-link[data-nav-key="settings"] + .mobile-nav-children';
  const SVG = 'http://www.w3.org/2000/svg';

  const address = () => window.location.pathname + window.location.search;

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

  // Badge, its color, what it means, the button and what the user has to confirm.
  const HANDLERS = {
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
      'Companion will open Open locally links instead of the older OpenLocally helper. The helper stays installed.',
    ],
    otherHandler: [
      'Other app',
      'warning',
      'Another app opens these links, not Companion.',
      'Reclaim from other app',
      'Companion will open Open locally links instead of the app that does now. That app stays installed.',
    ],
    unregistered: [
      'Not registered',
      'neutral',
      'No app opens these links yet.',
      'Register handler',
    ],
  };
  const UNKNOWN_HANDLER = ['Unknown', 'neutral', 'Companion couldn’t read which app opens these links.'];
  const isStatus = (value) => typeof value === 'string' && hasOwn(HANDLERS, value);

  function createHandlerSection() {
    const badge = create('span', { class: 'status-badge status-badge--neutral' }, 'Checking…');
    const explanation = createText();
    const program = createCode('');
    const programRow = createRow('Registered program', program);
    const refresh = createButton('Refresh');
    const register = createButton('', 'primary');
    const answer = createAnswer();
    const { element } = createSection(
      'Open locally handler',
      createText(
        'Which app this computer starts for ',
        createCode('creatorcrate-open://'),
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

    /** A key of `HANDLERS`, or null if it is unknown. */
    let status = null;
    /** `refresh`, `register` or, while nothing the user asked for is running, null. */
    let pending = null;
    const confirmation = createConfirmation({
      id: 'companion-handler',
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
      request('handler-register', seen);
    }

    onUserClick(refresh, refreshHandler);
    onUserClick(register, () => {
      if (pending) return;
      const seen = status;
      if (!isStatus(seen) || !HANDLERS[seen][3]) return;
      const consequence = HANDLERS[seen][4];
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
      const handler = status === null ? UNKNOWN_HANDLER : HANDLERS[status];
      const name = handler[0];
      const action = handler[3];
      badge.textContent = name;
      badge.className = `status-badge status-badge--${handler[1]}`;
      explanation.textContent = handler[2];
      const registered = asText(view.program);
      program.textContent = registered;
      programRow.hidden = !registered;
      const focused = document.activeElement === register;
      register.hidden = !action;
      register.textContent = action ?? '';
      if (action) {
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

  /** The mappings in a message, copied so that the page can't change them afterwards. */
  function copyEntries(received) {
    // Without a prototype, whose setters the page could define.
    const copies = { __proto__: null, length: 0 };
    if (!isArray(received)) return copies;
    for (let index = 0; index < received.length; index += 1) {
      const entry = received[index];
      const windowsRoot = entry?.windowsRoot;
      const linuxMount = entry?.linuxMount;
      if (typeof windowsRoot === 'string' && typeof linuxMount === 'string') {
        copies[copies.length] = { __proto__: null, windowsRoot, linuxMount };
        copies.length += 1;
      }
    }
    return copies;
  }

  function sameEntries(one, other) {
    if (one.length !== other.length) return false;
    for (let index = 0; index < one.length; index += 1) {
      if (one[index].windowsRoot !== other[index].windowsRoot) return false;
      if (one[index].linuxMount !== other[index].linuxMount) return false;
    }
    return true;
  }

  function createMappingsSection() {
    const list = create('ul', { role: 'list', style: 'list-style: none; margin: 0; padding: 0' });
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
    let entries = copyEntries(null);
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
      return create(
        'li',
        {
          class: 'kv',
          style: 'flex-wrap: wrap; align-items: center; padding: 0.625rem 0',
        },
        create(
          'span',
          { style: 'flex: 1 1 12rem; min-width: 0; overflow-wrap: anywhere', class: 'kv-value' },
          createCode(entry.windowsRoot),
          ' → ',
          createCode(entry.linuxMount),
        ),
        create('span', { style: 'display: flex; gap: 0.5rem' }, change, remove),
      );
    }

    function update(view) {
      const received = copyEntries(view.entries);
      if (!sameEntries(received, entries)) {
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
    const handler = createHandlerSection();
    const mappings = offersMappings ? createMappingsSection() : null;
    const cleared = `the saved install URL${mappings ? ', the folder mappings' : ''} and Companion’s sign-in, cookies and cache for CreatorCrate`;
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
    const element = create(
      'div',
      { class: 'settings-layout', 'data-companion-settings': '' },
      create(
        'div',
        { class: 'settings-content settings-open-locally-content' },
        connection.element,
        handler.element,
        ...(mappings ? [mappings.element] : []),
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
    if (back) {
      // Without CreatorCrate's sidebar and header.
      element.style.width = '100%';
      element.style.maxWidth = '40rem';
      element.prepend(
        create('header', { class: 'page-heading' }, back),
        create('h1', {}, TITLE),
      );
    }
    const confirmations = [handler, mappings].flatMap((it) => (it ? [it.confirmation] : []));
    confirmations.push(confirmation);
    return { element, reset, say: answer.say, handler, mappings, confirmations };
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

  function show() {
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
    document.title = `CreatorCrate — Settings — ${TITLE}`;
    undo.push(() => { document.title = title; });
    if (hasShell) setText('.app-section-title, .mobile-nav-section', `Settings — ${TITLE}`);

    view = { ...content, main, undo, hideContent, resetting: false, closing: false };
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
    if (view) {
      view.main.focus({ preventScroll: true });
    } else if (document.getElementById('main-content')) {
      // Changing `location.hash` instead would send `popstate`.
      window.history.pushState({ [KEY]: true }, '', HASH);
      show();
    } else {
      // Not a page of CreatorCrate's layout, for example an image.
      window.location.assign(`/${HASH}`);
    }
  }

  function close() {
    if (!view || view.closing || view.resetting) return;
    if (window.history.state?.[KEY]) {
      // `popstate` hides the page.
      view.closing = true;
      window.history.back();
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
  }

  // ---- Failed links

  /** What tells the user that a link didn't work, or null. There is never more than one. */
  let banner = null;

  function createBanner() {
    const text = create('div', { style: 'flex: 1 1 auto; min-width: 0; overflow-wrap: anywhere' });
    const dismiss = create('button', {
      type: 'button',
      class: 'button button-secondary button-small',
      style: 'flex: none',
      'aria-label': 'Dismiss Open locally error',
    }, 'Dismiss');
    const element = create(
      'div',
      {
        role: 'alert',
        'aria-label': 'Open locally error',
        'data-companion-notice': '',
        // On top of everything without moving the page, which may hold unsaved input.
        popover: 'manual',
        style: 'position: fixed; inset: 1rem 1rem auto; width: auto; max-width: 44rem; height: auto; margin: 0 auto; padding: 0; border: 0; overflow: visible; color: var(--text); background: var(--bg); border-radius: 0 var(--radius-lg) var(--radius-lg) 0; box-shadow: 0 0.5rem 2rem rgb(0 0 0 / 0.5); z-index: 2147483647',
      },
      create(
        'div',
        { class: 'notice notice--error', style: 'display: flex; align-items: flex-start; gap: 1rem; margin: 0' },
        text,
        dismiss,
      ),
    );
    // Where the user was before going to the button.
    let before = null;
    element.addEventListener('focusin', ({ relatedTarget }) => {
      if (!element.contains(relatedTarget)) before = relatedTarget;
    });
    dismiss.addEventListener('click', () => {
      const focused = element.contains(document.activeElement);
      banner = null;
      element.remove();
      if (!focused) return;
      const target = before?.isConnected ? before : document.getElementById('main-content');
      target?.focus({ preventScroll: true });
    });
    return { element, text };
  }

  /** Everything outside an open dialog is out of the user's reach. */
  function placeBanner() {
    if (!banner) return;
    const dialog = [...document.querySelectorAll('dialog:modal')].at(-1);
    const parent = dialog ?? document.body;
    if (banner.element.parentNode === parent) return;
    parent.prepend(banner.element);
    // Without it the fixed position still shows the banner.
    banner.element.showPopover?.();
    dialog?.addEventListener('close', placeBanner, { once: true });
  }

  let failedAtStart = null;
  function linkFailed(message) {
    if (!started) {
      failedAtStart = message;
      return;
    }
    banner ??= createBanner();
    // New elements, so that the same text is read out again.
    banner.text.replaceChildren(
      create('p', {}, create('strong', {}, 'Open locally didn’t work')),
      create('p', { style: 'margin-top: 0.25rem' }, message),
    );
    placeBanner();
  }

  // ---- Messages from Companion

  window.addEventListener(channel, ({ detail }) => {
    switch (detail.type) {
      case 'open': return open();
      case 'resetFailed': return resetFailed(asText(detail.message));
      case 'handler': return view?.handler.update(detail);
      case 'mappings': return view?.mappings?.update(detail);
      case 'linkFailed': return linkFailed(asText(detail.message));
      default: return undefined;
    }
  });

  window.addEventListener('popstate', (event) => {
    const wanted = window.location.hash === HASH;
    if (wanted === Boolean(view)) return;
    // Only this page has changed. CreatorCrate would load the list below it again.
    if (address() === contentAddress) event.stopImmediatePropagation();
    if (wanted) show();
    else hide();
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
    // CreatorCrate may have refreshed parts of its page.
    view?.hideContent();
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

    if (window.location.hash === HASH) {
      // Reloaded, or reached through the history. A redirect to the login page keeps the
      // hash, but the user has to see the login form there.
      if (document.querySelector('.app-sidebar')) show();
      else window.history.replaceState(null, '', address());
    }
    if (openAtStart) open();
    if (failedAtStart) linkFailed(failedAtStart);
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', start, { once: true });
  } else {
    start();
  }
}
