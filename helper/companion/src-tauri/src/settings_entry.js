// Adds "Companion Settings" to CreatorCrate: an entry in both settings menus and the page it
// opens, which takes the place of the current page's content.
//
// Runs in every document of `main` before the page's own scripts, and in subframes on
// Windows. The page gets no access to Companion. Confirming a reset only starts a navigation
// to `trigger`, which Companion cancels. Companion in turn sends the event `channel`.
({ origin, version, channel, trigger }) => {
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

  // Functions from before the page could replace them. Whatever leads to a reset uses only
  // these, so that the page can't get hold of a callback and call it instead of the user.
  const { apply } = Reflect;
  const { stopImmediatePropagation } = Event.prototype;
  const { addEventListener } = EventTarget.prototype;
  const defer = window.setTimeout;

  // The Navigation API would show `trigger` to scripts of the page. This listener comes first
  // and doesn't read the event.
  let requesting = false;
  window.navigation?.addEventListener('navigate', (event) => {
    if (requesting) apply(stopImmediatePropagation, event, []);
  }, true);

  function requestReset() {
    requesting = true;
    try {
      window.location.assign(trigger);
    } finally {
      requesting = false;
    }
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

  function createContent(back) {
    const row = (name, value) => create(
      'div',
      { class: 'kv' },
      create('span', { class: 'kv-key' }, name),
      create('span', { class: 'kv-value' }, create('code', {}, value)),
    );
    const status = create('p', { class: 'help-text', role: 'status' });
    const error = create('div', { role: 'alert' });
    const reset = create('button', {
      type: 'button',
      class: 'button button-danger',
      'aria-describedby': 'companion-reset-hint',
      'aria-haspopup': 'dialog',
    }, 'Reset app');
    const element = create(
      'div',
      { class: 'settings-layout', 'data-companion-settings': '' },
      create(
        'div',
        { class: 'settings-content settings-open-locally-content' },
        create(
          'div',
          { class: 'settings-section' },
          create('h2', {}, 'Connection'),
          create(
            'div',
            { class: 'settings-open-locally-section-body settings-open-locally-mapping-body' },
            row('CreatorCrate install URL', origin),
            row('Companion version', version),
          ),
        ),
        create(
          'div',
          // The grid already spaces the sections.
          { class: 'destructive-section', style: 'margin-top: 0' },
          create('h2', {}, 'Reset app'),
          create(
            'p',
            { id: 'companion-reset-hint' },
            'Disconnects Companion from CreatorCrate and starts over with setup. This removes the saved install URL and Companion’s sign-in, cookies and cache for CreatorCrate from this computer, and tries to sign you out on the server. Data on the server and your original project files stay as they are.',
          ),
          reset,
          create('div', {}, status, error),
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
    return { element, status, error, reset };
  }

  function createDialog() {
    const cancel = create('button', { type: 'button', class: 'button button-secondary', autofocus: '' }, 'Cancel');
    const confirm = create('button', { type: 'button', class: 'button button-danger' }, 'Confirm reset');
    const text = (content) => create('p', { class: 'app-dialog-description' }, content);
    const dialog = create(
      'dialog',
      {
        class: 'app-dialog app-dialog--utility app-confirmation-dialog',
        role: 'alertdialog',
        'aria-modal': 'true',
        'aria-labelledby': 'companion-reset-title',
        'aria-describedby': 'companion-reset-text',
      },
      create(
        'div',
        { class: 'app-dialog-card', role: 'document' },
        create('header', { class: 'app-dialog-header' }, create('h2', { id: 'companion-reset-title' }, 'Reset Companion?')),
        create(
          'div',
          { id: 'companion-reset-text' },
          text('This removes the saved install URL and Companion’s sign-in, cookies and cache for CreatorCrate from this computer. Companion also tries to sign you out on the server.'),
          text('Data on the server and your original project files stay as they are.'),
        ),
        create('footer', { class: 'app-dialog-footer', style: 'margin-top: 1rem' }, cancel, confirm),
      ),
    );
    return { dialog, cancel, confirm };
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
    const { dialog, cancel, confirm } = createDialog();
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

    view = { ...content, main, dialog, undo, hideContent, resetting: false, closing: false };
    content.reset.addEventListener('click', () => {
      if (view.resetting) return;
      dialog.showModal();
      classes.add('app-dialog-open');
      cancel.focus();
    });
    cancel.addEventListener('click', closeDialog);
    apply(addEventListener, confirm, ['click', (event) => {
      // Scripts of the page can't confirm for the user.
      if (event.isTrusted) startReset();
    }]);
    dialog.addEventListener('cancel', (event) => {
      event.preventDefault();
      closeDialog();
    });
    dialog.addEventListener('keydown', (event) => {
      if (event.key !== 'Tab') return;
      event.preventDefault();
      (document.activeElement === cancel ? confirm : cancel).focus();
    });

    main.append(content.element);
    hideContent();
    document.body.append(dialog);
    window.scrollTo({ top: 0, behavior: 'instant' });
    main.focus({ preventScroll: true });
    schedule();
  }

  function hide() {
    const { element, dialog, undo } = view;
    view = null;
    if (dialog.open) document.body.classList.remove('app-dialog-open');
    dialog.remove();
    element.remove();
    for (const revert of undo.reverse()) revert();
    schedule();
  }

  function closeDialog() {
    if (!view?.dialog.open) return;
    view.dialog.close();
    document.body.classList.remove('app-dialog-open');
    view.reset.focus();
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
    // Hides this function and its caller from `Function.caller` and `Error.prepareStackTrace`
    // in functions that the page has replaced, such as the dialog's `close`.
    'use strict';
    if (view.resetting) return;
    view.resetting = true;
    closeDialog();
    // Disabling the button would drop keyboard focus.
    view.reset.setAttribute('aria-disabled', 'true');
    view.error.replaceChildren();
    view.status.textContent = 'Resetting Companion…';
    // Signing out blocks the page, so the text has to be on screen before that.
    apply(defer, window, [requestReset, 100]);
  }

  function resetFailed(message) {
    if (!view) return;
    view.resetting = false;
    view.reset.removeAttribute('aria-disabled');
    view.status.textContent = '';
    view.error.replaceChildren(create('div', { class: 'error-summary' }, message));
  }

  window.addEventListener(channel, ({ detail }) => {
    if (detail === null) open();
    else resetFailed(detail);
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
    if (modal && modal !== view.dialog) return;
    event.preventDefault();
    event.stopImmediatePropagation();
    if (modal) closeDialog();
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
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', start, { once: true });
  } else {
    start();
  }
}
