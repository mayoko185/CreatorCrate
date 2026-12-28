// Shows Manage Categories of CreatorCrate in a window of its own, see `detached.rs`.
//
// `settings_entry.js` calls this at the end of its own start, before any script of the page. It
// gets the means to ask Companion for something, which the page never does.
//
// The elements of the dialog move into the new window and back again. Everything that handles them
// stays in `main`: the scripts of the page keep their references and listeners. They also ask their
// `document` for elements and for the focus, which `connect` answers for the new window as well.
//
// Whatever goes wrong before the window is there, the dialog opens in the page, like in a browser. While
// `isEnabled` says that the user wants that anyway, none of this begins. A dialog that is in its window
// stays there until it is closed.
//
// On Windows, that window is transparent and the card of the dialog floats in it. `margins` is the
// space around the card, for its shadow: at the top, on both sides and at the bottom. On Linux, the
// window is opaque, the card fills it, and `margins` is 0.
({ channel, nativeDrag, margins, requestFrom, hideRequestsIn, isComplete, openInWindow, isEnabled }) => {
  const CATEGORIES = 'project-asset-category-management-dialog';
  /** Asks about something in there, so it has to appear where that is. */
  const CONFIRMATION = 'app-confirmation-dialog';
  /** CreatorCrate tells its page with this event, sent to the document of the dialog. */
  const CATEGORIES_CHANGED = 'project-asset-categories-changed';
  /** What CreatorCrate may handle for the whole document. Its other events have names of its own. */
  const MIRRORED = [
    'auxclick', 'cancel', 'change', 'click', 'close', 'dblclick', 'error', 'focusin', 'focusout',
    'fullscreenchange', 'fullscreenerror', 'input', 'keydown', 'keyup', 'load', 'pointercancel',
    'pointerdown', 'pointermove', 'pointerup', 'scroll', 'submit', 'toggle',
  ];
  /** For Companion's answer, and for the window with its styles, from the click on. */
  const PATIENCE = { answer: 1500, window: 4000 };
  /** For the answer about Companion's style sheet, without which the scroll bars look different. */
  const STYLED_WITHIN = 500;
  /** How long a navigation of `main` may take before a dialog may end it. */
  const LEAVING_FOR = 3000;
  const DRAG_DISTANCE = 4;
  const HEXADECIMAL = '0123456789abcdef';
  /** What scrolls in CreatorCrate's dialogs with the scroll bar of its style sheet. */
  const SCROLLERS = '.app-dialog-body, .asset-filter-multiselect-panel';
  /**
   * Marks them, only while they are in the window. WebKitGTK 2.50 ignores CreatorCrate's scroll bar, so
   * the style sheet in `platform/linux.rs` repeats it for this. On Windows, it changes nothing.
   */
  const SCROLLER = 'data-companion-scroller';
  const floats = margins.some((margin) => margin > 0);
  /** Between two requests. */
  const PAUSE = 40;
  const CONTROLS = 'a, button, input, select, textarea, summary, [role="button"], [contenteditable]';

  // From before the page could replace them.
  const { apply } = Reflect;
  const defer = window.setTimeout;
  const openWindow = window.open;
  const randomValues = Crypto.prototype.getRandomValues;
  const crypto = window.crypto;
  const { addEventListener, removeEventListener } = EventTarget.prototype;
  const { showModal, close: closeDialog } = HTMLDialogElement.prototype;
  const { getElementById, querySelector, querySelectorAll } = Document.prototype;
  const { contains } = Node.prototype;
  const getter = (type, name) => Object.getOwnPropertyDescriptor(type.prototype, name)?.get;
  const readActive = getter(Document, 'activeElement');
  const readFullscreen = getter(Document, 'fullscreenElement');
  const { exitFullscreen } = Document.prototype;
  const { requestAnimationFrame: nextFrame, cancelAnimationFrame: cancelFrame, MutationObserver } = window;

  const listen = (target, type, listener, options) => apply(addEventListener, target, [type, listener, options]);

  // Of several requests that directly follow each other, WebKitGTK only carries out the last one.
  // The page can replace the methods of arrays, and would see the requests in there.
  function newQueue() {
    let first = null;
    let last = null;
    let pausing = false;
    const next = () => {
      const entry = first;
      pausing = Boolean(entry);
      if (!entry) return;
      first = entry.following;
      apply(defer, window, [next, PAUSE]);
      entry.step();
    };
    return (step) => {
      const entry = { step, following: null };
      if (first) last.following = entry;
      else first = entry;
      last = entry;
      if (!pausing) next();
    };
  }

  // A request is a navigation that Companion cancels, and every new one ends the one before it. So
  // `main` only makes one to get a window, and not while it is about to show another page. All
  // others come from the window of the dialog.
  const inMain = newQueue();
  const ask = (action, parameters) => inMain(() => requestFrom(window, action, parameters));
  let leavingUntil = 0;
  const isLeaving = () => performance.now() < leavingUntil;
  /** The user's last click was on a link that shows no other page: a file, or a program of the system. */
  let staysHere = false;
  // Not for requests, which `hideRequestsIn` has kept from everybody.
  listen(window, 'beforeunload', () => {
    if (!staysHere) leavingUntil = performance.now() + LEAVING_FOR;
  });

  /** Asks from the window of the dialog. */
  function tell(session, action, parameters) {
    session.queue(() => {
      if (!session.opened.closed) requestFrom(session.opened, action, parameters);
    });
  }

  /** The dialog that has a window, or is about to get one. There is never more than one. */
  let current = null;

  // ---- What the page listens for in its document

  const listeners = [];
  const isCapture = (options) => Boolean(typeof options === 'object' ? options?.capture : options);
  const findListener = (type, listener, options) => listeners.findIndex((known) => known.type === type
    && known.listener === listener && isCapture(known.options) === isCapture(options));
  document.addEventListener = function addEventListenerInBoth(type, listener, options) {
    listen(this, type, listener, options);
    // One that is only for the next event would get another one in every window.
    if (!listener || options?.once || !MIRRORED.includes(type) || findListener(type, listener, options) >= 0) return;
    listeners.push({ type, listener, options });
    if (current?.view) listen(current.view.document, type, listener, options);
  };
  document.removeEventListener = function removeEventListenerInBoth(type, listener, options) {
    apply(removeEventListener, this, [type, listener, options]);
    const index = findListener(type, listener, options);
    if (index < 0) return;
    listeners.splice(index, 1);
    if (current?.view) apply(removeEventListener, current.view.document, [type, listener, options]);
  };

  // ---- Opening

  /** What the user has clicked or pressed a key on, only while that is being handled. */
  let used = null;
  for (const type of ['click', 'keydown']) {
    listen(window, type, (event) => {
      if (!event.isTrusted) return;
      // The user no longer wants what they are waiting for.
      if (event.key === 'Escape' && current && !current.view) finish(current, true);
      used = event.target;
      const link = used.closest?.('a[href]');
      staysHere = Boolean(link) && (link.hasAttribute('download') || !/^https?:$/.test(link.protocol));
      apply(defer, window, [() => { used = null; }, 0]);
    }, true);
  }

  function newNonce() {
    const bytes = apply(randomValues, crypto, [new Uint8Array(16)]);
    let nonce = '';
    for (let index = 0; index < 16; index += 1) nonce += HEXADECIMAL[bytes[index] >> 4] + HEXADECIMAL[bytes[index] & 15];
    return nonce;
  }

  /** An empty value leaves it to the style sheets of the page. */
  function setStyles(element, styles) {
    for (const [name, value] of Object.entries(styles)) element.style.setProperty(name, value);
  }

  /** Sets styles that `restoreStyles` takes back. */
  function restyle(session, element, styles) {
    for (const name of Object.keys(styles)) session.styles.push([element, name, element.style.getPropertyValue(name)]);
    setStyles(element, styles);
  }

  function restoreStyles(session) {
    for (const [element, name, value] of session.styles.reverse()) element.style.setProperty(name, value);
    session.styles = [];
  }

  HTMLDialogElement.prototype.showModal = function showModalInItsWindow() {
    const { id } = this;
    const view = current?.view;
    if (this === current?.dialog) {
      if (view) {
        // The page shows something else in the same dialog.
        apply(showModal, this, []);
        reveal(current);
      } else {
        // The user has clicked again while the window is on its way.
        this.setAttribute('open', '');
      }
      return;
    }
    if (view && id === CONFIRMATION && isAskedIn(view, this)) {
      showConfirmation(current, this);
      return;
    }
    if (isEnabled() && used && isComplete() && !isLeaving() && id === CATEGORIES && this.isConnected && !this.open
      && this.ownerDocument === document && getComputedStyle(document.body).display !== 'none') {
      begin(this, used);
      return;
    }
    apply(showModal, this, []);
  };

  function begin(dialog, trigger) {
    // As in the page, where a dialog can't be opened from below another one.
    if (current) finish(current, true);
    const session = {
      dialog, nonce: newNonce(), queue: newQueue(), opened: null, view: null, styles: [], marker: null, armed: false, maximized: false,
    };
    current = session;
    // The page goes on as if it was open. Nobody sees it until it is in its window.
    restyle(session, dialog, { visibility: 'hidden', 'pointer-events': 'none', position: 'fixed' });
    dialog.setAttribute('open', '');
    for (const element of [document.documentElement, trigger.closest?.('a, button') ?? trigger]) {
      if (element.style) restyle(session, element, { cursor: 'progress' });
    }
    const waitAtMost = (time, isDone) => apply(defer, window, [() => {
      if (current === session && !isDone()) stayInPage(session);
    }, time]);
    waitAtMost(PATIENCE.answer, () => session.armed);
    waitAtMost(PATIENCE.window, () => session.view);
    ask('dialog-arm', [session.nonce, dialog.id]);
  }

  /** Nothing is in the window yet, if there is one at all. */
  function giveUp(session) {
    current = null;
    if (!isLeaving()) ask('dialog-cancel', [session.nonce]);
    else if (session.opened) tell(session, 'dialog-close', [session.nonce]);
    restoreStyles(session);
  }

  /**
   * The page has set the focus while nobody could see the dialog, so that was lost. WebKitGTK doesn't
   * always set it by itself.
   */
  function openModal(dialog) {
    apply(showModal, dialog, []);
    if (!dialog.contains(apply(readActive, dialog.ownerDocument, []))) {
      (dialog.querySelector('[autofocus]') ?? dialog.querySelector('[data-dialog-close]'))?.focus({ preventScroll: true });
    }
  }

  /** There is no window, so the dialog opens like in a browser. */
  function stayInPage(session) {
    const { dialog } = session;
    giveUp(session);
    if (!dialog.open) return;
    dialog.removeAttribute('open');
    openModal(dialog);
  }

  /** What Companion says, in `main` or, once the dialog is there, in its window. */
  function heed({ detail }) {
    const session = current;
    if (!session || detail.dialog !== session.dialog.id) return;
    if (detail.type === 'dialogArmed' && !session.armed) {
      session.armed = true;
      session.opened = apply(openWindow, window, [`about:blank#${session.nonce}`, '', 'popup']);
      if (!session.opened) stayInPage(session);
    } else if (detail.type === 'dialogOpened' && !session.view) {
      if (detail.opened !== true) stayInPage(session);
      else if (session.opened && !session.moving) moveOut(session);
    } else if (detail.type === 'dialogStyled') {
      session.styled?.();
    } else if (detail.type === 'dialogCloseRequested' && session.view) {
      askToClose(session);
    } else if (detail.type === 'dialogMaximized' && session.view) {
      session.maximized = detail.maximized === true;
      session.place();
    }
  }
  listen(window, channel, heed);

  // ---- In the window

  /** Resolves once the new document has the styles of the page. */
  function copyStyles(target) {
    const loaded = [];
    for (const link of apply(querySelectorAll, document, ['link[rel="stylesheet"]'])) {
      const copy = target.createElement('link');
      copy.rel = 'stylesheet';
      copy.href = link.href;
      if (link.media) copy.media = link.media;
      loaded.push(new Promise((resolve) => {
        listen(copy, 'load', resolve);
        listen(copy, 'error', resolve);
      }));
      target.head.append(copy);
    }
    return Promise.race([
      Promise.all(loaded),
      new Promise((resolve) => { apply(defer, window, [resolve, PATIENCE.window / 2]); }),
    ]);
  }

  /**
   * On Linux, Companion's style sheet is only for the addresses of CreatorCrate. WebKitGTK has compared
   * them while the window was blank. It has the address of `main` now, so Companion hands the style
   * sheet over again. What is there before that ignores it.
   */
  const isStyled = (session) => Promise.race([
    new Promise((resolve) => {
      session.styled = resolve;
      tell(session, 'dialog-style', [session.nonce]);
    }),
    new Promise((resolve) => { apply(defer, window, [resolve, STYLED_WITHIN]); }),
  ]);

  async function moveOut(session) {
    const { dialog, opened: view } = session;
    session.moving = true;
    try {
      const target = view.document;
      // The empty document of a new window is in quirks mode, where the page would look different.
      target.open();
      target.write('<!DOCTYPE html><html><head></head><body></body></html>');
      target.close();
      // That has removed every listener, and nobody else has the window yet.
      hideRequestsIn(view);
      if (nativeDrag) await isStyled(session);
      await copyStyles(target);
    } catch {
      if (current === session) stayInPage(session);
      return;
    }
    // Closed or given up in the meantime.
    if (current !== session) return;
    if (!dialog.open || !dialog.isConnected || view.closed) {
      stayInPage(session);
      return;
    }
    try {
      enterWindow(session);
    } catch {
      if (current !== session) return;
      finish(session, false);
      dialog.removeAttribute('open');
      openModal(dialog);
    }
  }

  /** The new document has its styles. */
  function enterWindow(session) {
    const { dialog, opened: view } = session;
    const target = view.document;
    for (const [from, to] of [[document.documentElement, target.documentElement], [document.body, target.body]]) {
      if (from.lang) to.lang = from.lang;
      to.className = from.className;
      to.classList.remove('app-dialog-open');
      for (const [name, value] of Object.entries({
        margin: '0', padding: '0', width: '100%', height: '100%', 'min-height': '0', overflow: 'hidden', 'scrollbar-gutter': 'auto', background: floats ? 'transparent' : 'var(--surface-card)',
      })) to.style.setProperty(name, value);
    }
    target.title = dialog.querySelector('.app-dialog-header h2')?.textContent ?? '';

    restoreStyles(session);
    session.marker = document.createComment('dialog');
    dialog.before(session.marker);
    session.view = view;
    dialog.removeAttribute('open');
    target.body.append(dialog);
    session.unmark = markScrollers(dialog);
    connect(session);
    const card = dialog.querySelector('.app-dialog-card');
    restyle(session, dialog, {
      position: 'fixed', inset: '0', margin: '0', width: '100%', height: '100%', 'min-width': '0', 'max-width': 'none', 'max-height': 'none',
    });
    if (card) restyle(session, card, { 'box-sizing': 'border-box', height: '100%', 'max-height': 'none', 'border-radius': '0', 'box-shadow': 'none' });
    session.place = () => {};
    if (floats && card) float(session, card);
    const header = dialog.querySelector('.app-dialog-header');
    if (header) restyle(session, header, { flex: 'none', cursor: 'default', 'user-select': 'none', '-webkit-user-select': 'none' });
    openModal(dialog);
    // Nothing in `main` is covered.
    document.body.classList.remove('app-dialog-open');
    finishWhenClosed(session);
    addFrame(session, header);
    reveal(session);
  }

  /** The page has closed the dialog. That is heard once, so nothing is left to hear of a later one. */
  function finishWhenClosed(session) {
    listen(session.dialog, 'close', () => {
      if (current !== session) return;
      // The page has opened it again before this came.
      if (session.dialog.open) finishWhenClosed(session);
      else finish(session, false);
    }, { once: true });
  }

  /** Marks what scrolls in `dialog`, until the function that this returns takes all of that back. */
  function markScrollers(dialog) {
    const marked = new Set();
    const update = () => {
      for (const element of marked) {
        if (dialog.contains(element)) continue;
        element.removeAttribute(SCROLLER);
        marked.delete(element);
      }
      for (const element of dialog.querySelectorAll(SCROLLERS)) {
        if (marked.has(element)) continue;
        // WebKitGTK keeps the scroll bar that something already has. The style sheet stops this from
        // scrolling for a moment, so that it gets a new one.
        if (nativeDrag) {
          element.setAttribute(SCROLLER, 'new');
          element.getBoundingClientRect();
        }
        element.setAttribute(SCROLLER, '');
        marked.add(element);
      }
    };
    // CreatorCrate replaces the body of Manage Categories after every change. This runs before that is
    // drawn.
    const observer = new MutationObserver(update);
    observer.observe(dialog, { childList: true, subtree: true });
    update();
    return () => {
      observer.disconnect();
      for (const element of marked) element.removeAttribute(SCROLLER);
      marked.clear();
    };
  }

  /** Shows the window, or brings it to the front. */
  function reveal(session) {
    tell(session, 'dialog-show', [session.nonce, describeHeader(session)]);
  }

  /** Where Companion has to move the window by itself on Linux. */
  function describeHeader({ dialog, view }) {
    const rectangle = (element) => {
      const { x, y, width, height } = element.getBoundingClientRect();
      return { x, y, width, height };
    };
    const header = dialog.querySelector('.app-dialog-header');
    return JSON.stringify({
      viewportWidth: view.innerWidth,
      header: header ? rectangle(header) : { x: 0, y: 0, width: 0, height: 0 },
      controls: header ? [...header.querySelectorAll(CONTROLS)].map(rectangle) : [],
    });
  }

  // ---- The card in a transparent window. The sizes are those of `ui/chrome.css`.

  const RADIUS = 12;
  /** How far the strips for resizing reach out of the card, and with its border, how wide they are. */
  const OUTSIDE = 5;
  const STRIP = OUTSIDE + 1;
  const CORNER = OUTSIDE + RADIUS;
  // Follows the curve of the border at the top left. The others are mirrored.
  const CURVE = `path('M0 0H${CORNER}V${STRIP}A${RADIUS - 1} ${RADIUS - 1} 0 0 0 ${STRIP} ${CORNER}H0Z')`;
  const px = (value) => `${value}px`;
  /** The cursor of each direction, and how its corner is mirrored. */
  const DIRECTIONS = {
    North: ['ns-resize'],
    South: ['ns-resize'],
    East: ['ew-resize'],
    West: ['ew-resize'],
    NorthEast: ['nesw-resize', 'scaleX(-1)'],
    NorthWest: ['nwse-resize', 'none'],
    SouthEast: ['nwse-resize', 'scale(-1)'],
    SouthWest: ['nesw-resize', 'scaleY(-1)'],
  };

  /**
   * Adds the strips along the edges of the card to `parent`. They cover its border and what is
   * outside of it, so nothing in the card is ever below them.
   */
  function addStrips(session, parent) {
    const [top, side, bottom] = margins;
    return Object.entries(DIRECTIONS).map(([direction, [cursor, mirrored]]) => {
      const strip = session.view.document.createElement('div');
      const styles = {
        position: 'fixed', 'z-index': '100', cursor, 'touch-action': 'none', visibility: 'visible', width: px(STRIP), height: px(STRIP),
      };
      if (mirrored) Object.assign(styles, { width: px(CORNER), height: px(CORNER), 'clip-path': CURVE, transform: mirrored });
      if (direction.startsWith('North')) styles.top = px(top - OUTSIDE);
      if (direction.startsWith('South')) styles.bottom = px(bottom - OUTSIDE);
      if (direction.endsWith('West')) styles.left = px(side - OUTSIDE);
      if (direction.endsWith('East')) styles.right = px(side - OUTSIDE);
      if (/^(North|South)$/.test(direction)) Object.assign(styles, { left: px(side + RADIUS), right: px(side + RADIUS), width: 'auto' });
      if (/^(East|West)$/.test(direction)) Object.assign(styles, { top: px(top + RADIUS), bottom: px(bottom + RADIUS), height: 'auto' });
      setStyles(strip, styles);
      listen(strip, 'mousedown', (event) => {
        // The focus stays where it is.
        event.preventDefault();
        if (event.isTrusted && event.button === 0) tell(session, 'dialog-resize', [session.nonce, direction]);
      });
      parent.append(strip);
      return strip;
    });
  }

  /** Whether the window covers the screen, or all of it but the taskbar. */
  function fillsScreen(view) {
    const { width, height, availWidth, availHeight } = view.screen;
    const fills = (wide, high) => Math.abs(view.innerWidth - wide) <= 1 && Math.abs(view.innerHeight - high) <= 1;
    return fills(width, height) || fills(availWidth, availHeight);
  }

  function float(session, card) {
    const { view, dialog } = session;
    // Hides what the page darkens behind its dialogs, which would fill the window. Only what is
    // inherited gets there from here.
    restyle(session, dialog, { visibility: 'hidden' });
    restyle(session, card, { visibility: 'visible', border: '' });
    const strips = addStrips(session, dialog);
    session.place = () => {
      // As large as the screen, there is no space around the card. The page draws its border, its
      // corners and its shadow otherwise.
      const full = session.maximized || Boolean(apply(readFullscreen, view.document, []));
      const [top, side, bottom] = full ? [0, 0, 0] : margins;
      const area = {
        inset: `${px(top)} ${px(side)} ${px(bottom)}`, width: `calc(100% - ${px(2 * side)})`, height: `calc(100% - ${px(top + bottom)})`,
      };
      setStyles(dialog, area);
      setStyles(card, full ? { border: '0', 'border-radius': '0', 'box-shadow': 'none' } : { border: '', 'border-radius': '', 'box-shadow': '' });
      for (const strip of strips) strip.style.setProperty('display', full ? 'none' : 'block');
      session.placeConfirmation?.(area, full);
    };
    session.removeStrips = () => { for (const strip of strips) strip.remove(); };
    session.place();
    // Before anything is drawn in the new size. Companion's message comes later, but is sure.
    listen(view, 'resize', () => {
      session.maximized = fillsScreen(view);
      session.place();
    });
    listen(view.document, 'fullscreenchange', () => session.place());
    // The space around the card does nothing.
    for (const type of ['mousedown', 'contextmenu']) {
      listen(view, type, (event) => {
        if (event.target === view.document.documentElement || event.target === view.document.body) event.preventDefault();
      });
    }
  }

  /** Asked in a floating card, the question darkens only that. */
  function floatConfirmation(session, confirmation) {
    const mine = { styles: [] };
    const shade = session.view.document.createElement('div');
    const color = session.view.getComputedStyle(confirmation, '::backdrop').backgroundColor;
    setStyles(shade, { position: 'fixed', 'z-index': '-1', visibility: 'visible', background: color });
    // Like a click next to a dialog in the page.
    listen(shade, 'click', () => {
      if (!confirmation.hasAttribute('data-dialog-backdrop-static')) confirmation.dispatchEvent(new Event('cancel', { cancelable: true }));
    });
    listen(shade, 'mousedown', (event) => event.preventDefault());
    confirmation.prepend(shade);
    const strips = addStrips(session, confirmation);
    restyle(mine, confirmation, { visibility: 'hidden', inset: '0', 'max-height': '100%' });
    const card = confirmation.querySelector('.app-dialog-card');
    if (card) restyle(mine, card, { visibility: 'visible', 'max-height': '100%' });
    session.placeConfirmation = ({ inset, height }, full) => {
      setStyles(confirmation, { inset, 'max-height': `calc(${height} - 2rem)` });
      if (card) setStyles(card, { 'max-height': `calc(100vh - ${px(full ? 0 : margins[0] + margins[2])} - 2rem)` });
      setStyles(shade, { inset, 'border-radius': full ? '0' : px(RADIUS) });
      for (const strip of strips) strip.style.setProperty('display', full ? 'none' : 'block');
    };
    session.place();
    return () => {
      session.placeConfirmation = null;
      for (const element of [shade, ...strips]) element.remove();
      restoreStyles(mine);
    };
  }

  // ---- What the window does

  function addFrame(session, header) {
    const { view, dialog } = session;
    listen(view, channel, heed);
    // Whatever happens to the window, the dialog isn't lost with it.
    listen(view, 'pagehide', () => {
      if (current === session) finish(session, true, true);
    });
    // Links can open in another window from here as well, which leaves the dialog open.
    for (const type of ['click', 'auxclick']) listen(view, type, openInWindow, true);
    // The page only ever leaves for another address in `main`.
    listen(view, 'click', (event) => {
      const link = event.target.closest?.('a[href]');
      if (!link || event.defaultPrevented) return;
      event.preventDefault();
      const { href } = link;
      finish(session, true);
      window.location.assign(href);
    });
    listen(view, 'auxclick', (event) => {
      if (event.target.closest?.('a[href]')) event.preventDefault();
    }, true);
    listen(view, 'submit', (event) => event.preventDefault());
    // X11 has another name for Tab together with Shift. CreatorCrate keeps the focus in its dialogs only
    // if it is called Tab.
    listen(view, 'keydown', (event) => {
      if (!event.isTrusted || event.code !== 'Tab' || event.key === 'Tab') return;
      const { shiftKey } = event;
      const twin = new KeyboardEvent('keydown', { key: 'Tab', code: 'Tab', shiftKey, bubbles: true, cancelable: true });
      if (!event.target.dispatchEvent(twin)) event.preventDefault();
    }, true);
    listen(view, 'dragover', (event) => {
      if (!dialog.contains(event.target)) event.preventDefault();
    });

    if (nativeDrag) {
      let waiting = false;
      const report = () => {
        if (waiting) return;
        waiting = true;
        apply(defer, window, [() => {
          waiting = false;
          if (current === session) tell(session, 'dialog-layout', [session.nonce, describeHeader(session)]);
        }, 100]);
      };
      listen(view, 'resize', report);
      return;
    }

    const isHeader = (event) => header?.contains(event.target) && !event.target.closest(CONTROLS)
      && !apply(readFullscreen, view.document, []);
    let pressedAt = null;
    listen(view, 'mousedown', (event) => {
      pressedAt = null;
      if (!event.isTrusted || event.button !== 0 || !isHeader(event)) return;
      // The focus stays where it is.
      event.preventDefault();
      pressedAt = [event.clientX, event.clientY];
    }, true);
    listen(view, 'mousemove', (event) => {
      if (!pressedAt || !event.isTrusted) return;
      const [x, y] = pressedAt;
      if (Math.hypot(event.clientX - x, event.clientY - y) <= DRAG_DISTANCE) return;
      pressedAt = null;
      // The window has to catch up with the pointer, so this tells where it was pressed.
      if (event.buttons & 1) tell(session, 'dialog-drag', [session.nonce, x, y]);
    }, true);
    listen(view, 'mouseup', () => { pressedAt = null; }, true);
    listen(view, 'dblclick', (event) => {
      if (event.isTrusted && event.button === 0 && isHeader(event)) tell(session, 'dialog-maximize-toggle', [session.nonce]);
    }, true);
  }

  // ---- The document of `main` answers for both

  /**
   * What the page wants to do before the next frame is drawn, by the number that it got for that. While
   * the dialog has a window, each waits in both, because a covered or minimized `main` draws nothing.
   */
  const frames = new Map();
  let latestFrame = 0;

  /** Neither window draws `frame` any more. */
  function dropFrame({ view, own, other }) {
    apply(cancelFrame, window, [own]);
    if (view && !view.closed) view.cancelAnimationFrame(other);
  }

  /** Returns whether that was one of these. After the last one, the page has its own function again. */
  function forgetFrame(id) {
    const frame = frames.get(id);
    if (!frame) return false;
    frames.delete(id);
    dropFrame(frame);
    if (!frames.size && !current?.view) window.cancelAnimationFrame = cancelFrame;
    return true;
  }

  function requestInBoth(callback) {
    const view = current?.view;
    // The page has kept this function for longer than the window.
    if (!view) return apply(nextFrame, window, [callback]);
    latestFrame -= 1;
    const id = latestFrame;
    const run = (time) => {
      if (forgetFrame(id)) callback(time);
    };
    frames.set(id, { run, view, own: apply(nextFrame, window, [run]), other: view.requestAnimationFrame(run) });
    return id;
  }

  function cancelInBoth(id) {
    if (!forgetFrame(id)) apply(cancelFrame, window, [id]);
  }

  /**
   * The window closes, so everything that waits there ends at once. What the page still waits for goes on
   * in `main` alone, and the page can cancel it like before.
   */
  function leaveFrames() {
    window.requestAnimationFrame = nextFrame;
    for (const frame of frames.values()) {
      dropFrame(frame);
      frame.view = null;
      frame.own = apply(nextFrame, window, [frame.run]);
    }
    if (!frames.size) window.cancelAnimationFrame = cancelFrame;
  }

  /** Lets the scripts of the page find what has moved. */
  function connect(session) {
    const { view, dialog } = session;
    const target = view.document;
    for (const { type, listener, options } of listeners) listen(target, type, listener, options);
    listen(target, CATEGORIES_CHANGED, () => document.dispatchEvent(new Event(CATEGORIES_CHANGED)));

    const answer = (name, value) => Object.defineProperty(document, name, { configurable: true, ...value });
    answer('getElementById', { value: (id) => apply(getElementById, document, [id]) ?? apply(getElementById, target, [id]) });
    // Parts that CreatorCrate loads now keep asking the document that they were in at first, for example
    // for its question before something is deleted. By then, that may be in the next window.
    Object.defineProperty(target, 'getElementById', {
      configurable: true,
      value: (id) => apply(getElementById, target, [id]) ?? document.getElementById(id),
    });
    // Without the dialog itself, because nothing in `main` is below it.
    answer('querySelector', { value: (selector) => apply(querySelector, document, [selector]) ?? dialog.querySelector(selector) });
    answer('querySelectorAll', {
      value: (selector) => {
        const found = apply(querySelectorAll, document, [selector]);
        const moved = dialog.querySelectorAll(selector);
        return moved.length ? [...found, ...moved] : found;
      },
    });
    answer('contains', { value: (node) => apply(contains, document, [node]) || apply(contains, target, [node]) });
    answer('activeElement', {
      get() {
        const own = apply(readActive, document, []);
        const other = apply(readActive, target, []);
        const isInDialog = target.hasFocus() || (!document.hasFocus() && other && other !== target.body);
        return isInDialog ? other : own;
      },
    });
    answer('fullscreenElement', { get: () => apply(readFullscreen, target, []) ?? apply(readFullscreen, document, []) });
    answer('exitFullscreen', { value: () => apply(exitFullscreen, apply(readFullscreen, target, []) ? target : document, []) });

    window.requestAnimationFrame = requestInBoth;
    window.cancelAnimationFrame = cancelInBoth;
    session.disconnect = () => {
      for (const name of ['getElementById', 'querySelector', 'querySelectorAll', 'contains', 'activeElement', 'fullscreenElement', 'exitFullscreen']) delete document[name];
      leaveFrames();
      for (const { type, listener, options } of listeners) apply(removeEventListener, target, [type, listener, options]);
    };
  }

  // ---- Questions about something in the dialog

  const isAskedIn = (view, confirmation) => confirmation.ownerDocument === document
    && (confirmation.__creatorCrateAppDialogState?.opener?.ownerDocument === view.document || view.document.hasFocus());

  function showConfirmation(session, confirmation) {
    const marker = document.createComment('confirmation');
    confirmation.before(marker);
    session.view.document.body.append(confirmation);
    const unmark = markScrollers(confirmation);
    const sink = floats ? floatConfirmation(session, confirmation) : null;
    session.takeBackConfirmation = () => {
      session.takeBackConfirmation = null;
      if (confirmation.open) apply(closeDialog, confirmation, []);
      sink?.();
      unmark();
      marker.replaceWith(confirmation);
    };
    listen(confirmation, 'close', () => {
      if (!confirmation.open) session.takeBackConfirmation?.();
    }, { once: true });
    apply(showModal, confirmation, []);
  }

  // ---- Closing

  /** The same as Escape, for the topmost dialog in the window. */
  function askToClose(session) {
    const confirmation = apply(getElementById, session.view.document, [CONFIRMATION]);
    if (confirmation?.open) confirmation.dispatchEvent(new Event('cancel', { cancelable: true }));
    apply(defer, window, [() => {
      // An open menu in the dialog takes the first one for itself.
      for (let tries = 0; tries < 3 && current === session && session.dialog.open; tries += 1) {
        session.dialog.dispatchEvent(new Event('cancel', { cancelable: true }));
      }
    }, 0]);
  }

  /**
   * Takes the dialog back into the page. The page has already heard of its end unless this has to
   * `close` it. The window can't say anything any more if it is `gone`.
   */
  function finish(session, close, gone = false) {
    const { dialog, marker } = session;
    if (!session.view) {
      if (close && dialog.open) apply(closeDialog, dialog, []);
      giveUp(session);
      return;
    }
    session.takeBackConfirmation?.();
    current = null;
    session.unmark?.();
    if (marker.isConnected) marker.replaceWith(dialog);
    else dialog.remove();
    session.disconnect?.();
    // The window may still change its size, but the dialog is no longer in it.
    session.place = () => {};
    session.removeStrips?.();
    restoreStyles(session);
    if (close && dialog.open) apply(closeDialog, dialog, []);
    if (!gone) tell(session, 'dialog-close', [session.nonce]);
    // Companion closes the window together with the page if that is about to go.
    else if (!isLeaving()) ask('dialog-cancel', [session.nonce]);
  }
}
