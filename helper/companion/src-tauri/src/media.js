// Shows a video, pictures or a comic in a window of its own, see `media.rs`.
//
// Companion runs this once, after `media_opener.js` has given the window an empty document and a text
// that says what to show. Everything here belongs to this window: its document, the modules of
// CreatorCrate that it loads by itself, and what they fetch with the session of the user. So `main` may
// go to another page or close.
//
// The page gets no access to Companion. What the user asks for starts a navigation to a reserved
// address with `secret` in it, which Companion cancels. No other window has the same.
//
// The frame of the window is that of `detached.js`, with two more buttons in the header. `margins` is the
// transparent space around the card on Windows, and 0 on Linux.
({ origin, channel, secret, nonce, dialogId, nativeDrag, margins }) => {
  if (window !== window.top || window.origin !== origin) return;

  const VIDEO = 'asset-video-preview-dialog';
  const DRAG_DISTANCE = 4;
  const STYLED_WITHIN = 4000;
  /** Far more than any title has room for. */
  const TITLE_LENGTH = 300;
  const NAMES = '[data-asset-video-preview-title], [data-unified-viewer-title]';
  const CONTROLS = 'a, button, input, select, textarea, summary, [role="button"], [role="group"], [contenteditable]';
  const SCROLLERS = '.app-dialog-body, .asset-filter-multiselect-panel';
  const SCROLLER = 'data-companion-scroller';
  /** Nothing of this belongs into a dialog that only shows something. */
  const FOREIGN = 'script, style, link, meta, base, iframe, frame, object, embed, form, template';
  const SVG = 'http://www.w3.org/2000/svg';
  /** Drawn like CreatorCrate's cross. */
  const ICONS = {
    minimize: 'M6 12h12',
    maximize: 'M6 6h12v12H6z',
    restore: 'M9 9V5h10v10h-4M5 9h10v10H5z',
  };
  const floats = margins.some((margin) => margin > 0);
  const px = (value) => `${value}px`;

  // ---- Requests

  let requesting = false;
  const hideRequest = (event) => { if (requesting) event.stopImmediatePropagation(); };
  window.navigation?.addEventListener('navigate', hideRequest, true);
  window.addEventListener('beforeunload', hideRequest, true);

  // From before the modules of CreatorCrate could replace them. They could also replace the methods of
  // arrays, and would see `secret` in there.
  const { apply } = Reflect;
  const defer = window.setTimeout;
  const encodeText = window.encodeURIComponent;
  const openPopup = window.open;
  function encode(value) {
    try {
      return apply(encodeText, window, [value]);
    } catch {
      // Half of a surrogate pair.
      return '';
    }
  }
  function addressOf(action, parameters) {
    let address = `creatorcrate-companion:${action}?${secret}&${nonce}`;
    for (let index = 0; index < parameters.length; index += 1) address += `&${encode(parameters[index])}`;
    return address;
  }

  // Of several requests that directly follow each other, WebKitGTK only carries out the last one.
  let first = null;
  let last = null;
  let pausing = false;
  function next() {
    const entry = first;
    pausing = Boolean(entry);
    if (!entry) return;
    first = entry.following;
    apply(defer, window, [next, 40]);
    requesting = true;
    try {
      window.location.assign(entry.address);
    } finally {
      requesting = false;
    }
  }
  function tell(action, ...parameters) {
    const entry = { address: addressOf(action, parameters), following: null };
    if (first) last.following = entry;
    else first = entry;
    last = entry;
    if (!pausing) next();
  }

  /** The address of the link that the user has opened the menu of, or an empty text if it leads to no page. */
  let menuLink = '';
  /** What is waiting to hear whether the window is maximized. */
  const followers = [];
  window.addEventListener(channel, (event) => {
    const { detail } = event;
    if (detail.type === 'mediaEnding') {
      for (const video of document.querySelectorAll('video')) {
        video.pause();
        video.removeAttribute('src');
        video.load();
      }
    } else if (detail.type === 'mediaMaximized') {
      for (const follow of followers) follow(detail.maximized === true);
    } else if (detail.type === 'linkMenu') {
      // Companion asks before it shows the menu. This is how to say yes.
      if (detail.address !== '' && detail.address === menuLink) event.preventDefault();
    }
  });

  // ---- What the window shows

  const isOwn = (address) => {
    try {
      return new URL(address, origin).origin === origin;
    } catch {
      return false;
    }
  };

  /** Takes the text of `main`. It is one of CreatorCrate's own pages, but that isn't taken for granted. */
  function takeSnapshot() {
    const note = document.querySelector('meta[name="companion-media"]');
    const snapshot = JSON.parse(note.content);
    note.remove();
    const isValid = snapshot.id === dialogId && typeof snapshot.shell === 'string'
      && Array.isArray(snapshot.styles) && snapshot.styles.length > 0 && snapshot.styles.every(({ href }) => isOwn(href))
      && (dialogId !== VIDEO || (typeof snapshot.src === 'string' && isOwn(snapshot.src) && isOwn(snapshot.href)));
    if (!isValid) throw new Error('nothing to show');
    return snapshot;
  }

  /** Resolves once the style sheets of the page are there. There are no others. */
  function addStyles(styles) {
    const loaded = styles.map(({ href, media }) => new Promise((resolve) => {
      const link = document.createElement('link');
      link.rel = 'stylesheet';
      link.href = href;
      if (media) link.media = media;
      link.addEventListener('load', resolve);
      link.addEventListener('error', resolve);
      document.head.append(link);
    }));
    return Promise.race([Promise.all(loaded), new Promise((resolve) => { window.setTimeout(resolve, STYLED_WITHIN); })]);
  }

  /** Made from text in this window, so that its elements know nothing of `main`. */
  function createDialog(shell) {
    const dialog = new DOMParser().parseFromString(shell, 'text/html').getElementById(dialogId);
    if (dialog?.localName !== 'dialog') throw new Error('no dialog');
    for (const element of dialog.querySelectorAll(FOREIGN)) element.remove();
    for (const element of [dialog, ...dialog.querySelectorAll('*')]) {
      for (const { name, value } of [...element.attributes]) {
        const isAddress = ['href', 'src', 'action', 'formaction', 'xlink:href'].includes(name);
        if (name.startsWith('on') || (isAddress && !isOwn(value))) element.removeAttribute(name);
      }
    }
    dialog.removeAttribute('open');
    return document.adoptNode(dialog);
  }

  const load = (name) => import(`${origin}/client/${name}.js`);

  /** Resolves once the window shows something, which nothing guarantees. */
  const isDrawn = () => Promise.race([
    new Promise((resolve) => { window.requestAnimationFrame(() => window.requestAnimationFrame(resolve)); }),
    new Promise((resolve) => { window.setTimeout(resolve, 1000); }),
  ]);

  async function start() {
    const snapshot = takeSnapshot();
    const [html, body] = [document.documentElement, document.body];
    html.lang = snapshot.lang;
    [html.className, body.className] = snapshot.classes;
    for (const element of [html, body]) {
      setStyles(element, {
        margin: '0', padding: '0', width: '100%', height: '100%', 'min-height': '0', overflow: 'hidden', 'scrollbar-gutter': 'auto', background: floats ? 'transparent' : 'var(--surface-card)',
      });
    }
    const isVideo = dialogId === VIDEO;
    const [dialogs, dropdowns, content] = await Promise.all([
      load('app-dialogs'), load('dropdowns'), load(isVideo ? 'asset-video-playback' : 'unified-viewer'), addStyles(snapshot.styles),
    ]);
    const dialog = createDialog(snapshot.shell);
    body.append(dialog);
    const frame = addFrame(dialog);

    // In the order of `creatorcrate.js`.
    dropdowns.enhanceDropdowns(document);
    dialogs.enhanceAppDialogs(document);
    let opened;
    if (isVideo) {
      content.enhanceVideoPlayback(document);
      // Stands for the card that the user has clicked in `main`.
      const card = document.createElement('a');
      card.setAttribute('data-video-src', snapshot.src);
      card.setAttribute('data-video-title', snapshot.title);
      card.setAttribute('href', snapshot.href);
      opened = content.openAssetVideoPreview(document, card, dialogs.openAppDialogById);
    } else {
      content.enhanceUnifiedViewer(document);
      const viewer = content.unifiedViewerFor(document);
      opened = snapshot.comic
        ? viewer.openComic(snapshot.comic, { opener: null, reader: snapshot.reader })
        : viewer.open(snapshot.source, { opener: null, autoplay: snapshot.autoplay === true });
    }
    if (!opened || !dialog.open) throw new Error('it did not open');
    dialog.addEventListener('close', () => {
      if (!dialog.open) tell('dialog-close');
    });
    followTitle(dialog);
    // WebKitGTK gets stuck if a video begins in a window that isn't there yet.
    const video = dialog.querySelector('video');
    video?.pause();
    frame.show();
    await isDrawn();
    video?.play().catch(() => {});
  }

  /** Names the window after what it shows, also when that changes, or else after its dialog. */
  function followTitle(dialog) {
    let told = null;
    let isDue = false;
    const update = () => {
      isDue = false;
      const text = (selector) => dialog.querySelector(selector)?.textContent.trim();
      const title = (text(NAMES) || text('.app-dialog-header h2') || '').slice(0, TITLE_LENGTH).replace(/[\uD800-\uDBFF]$/, '');
      if (title === told) return;
      told = title;
      document.title = title;
      tell('media-title', title);
    };
    update();
    const observer = new MutationObserver(() => {
      if (isDue) return;
      isDue = true;
      window.setTimeout(update, 150);
    });
    for (const element of dialog.querySelectorAll(NAMES)) {
      observer.observe(element, { childList: true, characterData: true, subtree: true });
    }
  }

  // ---- The frame, like in `detached.js`

  function setStyles(element, styles) {
    for (const [name, value] of Object.entries(styles)) element.style.setProperty(name, value);
  }

  /** Marks what scrolls. The elements stay in this window, so nothing has to be taken back. */
  function markScrollers(dialog) {
    const update = () => {
      for (const element of dialog.querySelectorAll(SCROLLERS)) {
        if (element.hasAttribute(SCROLLER)) continue;
        // WebKitGTK keeps the scroll bar that something already has.
        if (nativeDrag) {
          element.setAttribute(SCROLLER, 'new');
          element.getBoundingClientRect();
        }
        element.setAttribute(SCROLLER, '');
      }
    };
    new MutationObserver(update).observe(dialog, { childList: true, subtree: true });
    update();
  }

  const RADIUS = 12;
  const OUTSIDE = 5;
  const STRIP = OUTSIDE + 1;
  const CORNER = OUTSIDE + RADIUS;
  const CURVE = `path('M0 0H${CORNER}V${STRIP}A${RADIUS - 1} ${RADIUS - 1} 0 0 0 ${STRIP} ${CORNER}H0Z')`;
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

  function addStrips(parent) {
    const [top, side, bottom] = margins;
    return Object.entries(DIRECTIONS).map(([direction, [cursor, mirrored]]) => {
      const strip = document.createElement('div');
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
      strip.addEventListener('mousedown', (event) => {
        event.preventDefault();
        if (event.isTrusted && event.button === 0) tell('dialog-resize', direction);
      });
      parent.append(strip);
      return strip;
    });
  }

  function fillsScreen() {
    const { width, height, availWidth, availHeight } = window.screen;
    const fills = (wide, high) => Math.abs(window.innerWidth - wide) <= 1 && Math.abs(window.innerHeight - high) <= 1;
    return fills(width, height) || fills(availWidth, availHeight);
  }

  function float(dialog, card) {
    let maximized = false;
    setStyles(dialog, { visibility: 'hidden' });
    setStyles(card, { visibility: 'visible' });
    const strips = addStrips(dialog);
    const place = () => {
      const full = maximized || Boolean(document.fullscreenElement);
      const [top, side, bottom] = full ? [0, 0, 0] : margins;
      setStyles(dialog, { inset: `${px(top)} ${px(side)} ${px(bottom)}`, width: `calc(100% - ${px(2 * side)})`, height: `calc(100% - ${px(top + bottom)})` });
      setStyles(card, full ? { border: '0', 'border-radius': '0', 'box-shadow': 'none' } : { border: '', 'border-radius': '', 'box-shadow': '' });
      for (const strip of strips) strip.style.setProperty('display', full ? 'none' : 'block');
    };
    place();
    followers.push((value) => {
      maximized = value;
      place();
    });
    // Before anything is drawn in the new size. Companion's message comes later, but is sure.
    window.addEventListener('resize', () => {
      maximized = fillsScreen();
      place();
    });
    document.addEventListener('fullscreenchange', place);
    for (const type of ['mousedown', 'contextmenu']) {
      window.addEventListener(type, (event) => {
        if (event.target === document.documentElement || event.target === document.body) event.preventDefault();
      });
    }
  }

  /** One of the buttons of the window. CreatorCrate's style sheet makes it look like the cross. */
  function createButton(action) {
    const button = document.createElement('button');
    button.type = 'button';
    button.className = 'app-dialog-close button button-small button-secondary';
    const icon = document.createElementNS(SVG, 'svg');
    const path = document.createElementNS(SVG, 'path');
    for (const [name, value] of Object.entries({
      viewBox: '0 0 24 24', fill: 'none', stroke: 'currentColor', 'stroke-width': '2', 'aria-hidden': 'true', focusable: 'false',
    })) icon.setAttribute(name, value);
    icon.append(path);
    button.append(icon);
    button.addEventListener('click', (event) => {
      if (event.isTrusted) action();
    });
    const show = (name, label) => {
      path.setAttribute('d', ICONS[name]);
      button.setAttribute('aria-label', label);
      button.title = label;
    };
    return [button, show];
  }

  /** Puts them left of the cross. Nothing in the gaps between the three moves the window. */
  function addButtons(header) {
    const group = document.createElement('div');
    group.setAttribute('role', 'group');
    group.setAttribute('aria-label', 'Window');
    setStyles(group, { display: 'flex', flex: 'none', gap: '0.25rem' });
    const [minimize, showMinimize] = createButton(() => tell('media-minimize'));
    const [maximize, showMaximize] = createButton(() => tell('dialog-maximize-toggle'));
    showMinimize('minimize', 'Minimize');
    const follow = (maximized) => {
      const label = maximized ? 'Restore' : 'Maximize';
      showMaximize(maximized ? 'restore' : 'maximize', label);
    };
    follow(false);
    followers.push(follow);
    group.append(minimize, maximize, header.querySelector('.app-dialog-close'));
    header.append(group);
    // The viewer in full screen is no window that could be maximized.
    document.addEventListener('fullscreenchange', () => {
      for (const button of [minimize, maximize]) button.style.setProperty('display', document.fullscreenElement ? 'none' : '');
    });
  }

  /** Whether `link` leads to a page of CreatorCrate that a window can show, like in `settings_entry.js`. */
  function leadsToPage(link) {
    const written = link.getAttribute('href').trim();
    return isOwn(link.href) && written !== '' && written !== '#' && !link.hasAttribute('download')
      && !link.hash.startsWith('#companion-settings');
  }

  /**
   * This window never shows a page. Companion opens a link in another one of CreatorCrate's or in the
   * browser. It closes this window after a plain click that has opened a page of CreatorCrate.
   */
  function followLinks() {
    const linkOf = (event) => {
      const link = event.target.closest?.('a[href]');
      return link instanceof HTMLAnchorElement ? link : null;
    };
    for (const type of ['click', 'auxclick']) {
      window.addEventListener(type, (event) => {
        const link = linkOf(event);
        if (!link || event.defaultPrevented) return;
        event.preventDefault();
        if (!event.isTrusted || event.button > 1 || (isOwn(link.href) && !leadsToPage(link))) return;
        const stays = event.button === 1 || event.ctrlKey || event.shiftKey || link.target.toLowerCase() === '_blank';
        tell(stays ? 'media-open' : 'media-follow', link.href);
      });
    }
    window.addEventListener('contextmenu', (event) => {
      if (!event.isTrusted) return;
      const link = linkOf(event);
      menuLink = link && leadsToPage(link) ? link.href : '';
      // WebKitGTK doesn't wait for an answer, so Companion hears it before the menu. A navigation would
      // come too late.
      if (nativeDrag) apply(openPopup, window, [addressOf('media-menu', [menuLink])]);
    }, true);
  }

  function addFrame(dialog) {
    const card = dialog.querySelector('.app-dialog-card');
    const header = dialog.querySelector('.app-dialog-header');
    setStyles(dialog, {
      position: 'fixed', inset: '0', margin: '0', width: '100%', height: '100%', 'min-width': '0', 'max-width': 'none', 'max-height': 'none',
    });
    setStyles(card, { 'box-sizing': 'border-box', height: '100%', 'max-height': 'none', 'border-radius': '0', 'box-shadow': 'none' });
    setStyles(header, { flex: 'none', cursor: 'default', 'user-select': 'none', '-webkit-user-select': 'none' });
    markScrollers(dialog);
    addButtons(header);
    if (floats) float(dialog, card);
    followLinks();

    window.addEventListener('submit', (event) => event.preventDefault());
    window.addEventListener('dragover', (event) => {
      if (!dialog.contains(event.target)) event.preventDefault();
    });
    // X11 has another name for Tab together with Shift.
    window.addEventListener('keydown', (event) => {
      if (!event.isTrusted || event.code !== 'Tab' || event.key === 'Tab') return;
      const twin = new KeyboardEvent('keydown', { key: 'Tab', code: 'Tab', shiftKey: event.shiftKey, bubbles: true, cancelable: true });
      if (!event.target.dispatchEvent(twin)) event.preventDefault();
    }, true);

    const describeHeader = () => {
      const rectangle = (element) => {
        const { x, y, width, height } = element.getBoundingClientRect();
        return { x, y, width, height };
      };
      return JSON.stringify({
        viewportWidth: window.innerWidth,
        header: rectangle(header),
        controls: [...header.querySelectorAll(CONTROLS)].map(rectangle).filter(({ width, height }) => width > 0 && height > 0),
      });
    };
    const show = () => tell('dialog-show', describeHeader());

    if (nativeDrag) {
      let reporting = false;
      const report = () => {
        if (reporting) return;
        reporting = true;
        window.setTimeout(() => {
          reporting = false;
          tell('dialog-layout', describeHeader());
        }, 100);
      };
      window.addEventListener('resize', report);
      document.addEventListener('fullscreenchange', report);
      return { show };
    }

    const isHeader = (event) => header.contains(event.target) && !event.target.closest(CONTROLS) && !document.fullscreenElement;
    let pressedAt = null;
    window.addEventListener('mousedown', (event) => {
      pressedAt = null;
      if (!event.isTrusted || event.button !== 0 || !isHeader(event)) return;
      event.preventDefault();
      pressedAt = [event.clientX, event.clientY];
    }, true);
    window.addEventListener('mousemove', (event) => {
      if (!pressedAt || !event.isTrusted) return;
      const [x, y] = pressedAt;
      if (Math.hypot(event.clientX - x, event.clientY - y) <= DRAG_DISTANCE) return;
      pressedAt = null;
      if (event.buttons & 1) tell('dialog-drag', x, y);
    }, true);
    window.addEventListener('mouseup', () => { pressedAt = null; }, true);
    window.addEventListener('dblclick', (event) => {
      if (event.isTrusted && event.button === 0 && isHeader(event)) tell('dialog-maximize-toggle');
    }, true);
    return { show };
  }

  // Without the reason, which could contain addresses.
  start().catch(() => tell('media-failed'));
}
