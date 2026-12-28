// Adds "Companion Settings" to CreatorCrate: an entry in both settings menus and the page it
// opens, which takes the place of the current page's content. Also asks whether to save a
// login, tells the user when an Open locally link didn't work, and turns the header of the page
// into the title bar of the window. Links open in another window like in a browser.
//
// Runs in strict mode in every document of `main` before the page's own scripts, and in
// subframes on Windows. WebKitGTK also runs it in the windows of dialogs, which `main` has opened.
// The page gets no access to Companion. What the user asks for only starts a navigation to a
// reserved address with `secret` in it, which Companion cancels, or a popup with such an address,
// which it refuses. Companion in turn sends the event `channel`.
//
// `detach` is `detached.js` and `openMedia` is `media_opener.js`. They show some of the page's dialogs in
// windows of their own.
({ origin, version, channel, secret, offersMappings, detachedDialogs, passwordStorage, nativeDrag, dialogMargins }, detach, openMedia) => {
  // The window of a dialog. In WebKitGTK, one that a page has opened something in with `_self` is its
  // own opener.
  if (window.opener && window.opener !== window) return;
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
  const { stopImmediatePropagation, preventDefault } = Event.prototype;
  const { addEventListener } = EventTarget.prototype;
  const openPopup = window.open;
  const defer = window.setTimeout;
  const encodeText = window.encodeURIComponent;
  const hasOwn = Object.hasOwn;
  const isArray = Array.isArray;
  const getter = (type, name) => Object.getOwnPropertyDescriptor(type.prototype, name).get;
  const readTarget = getter(Event, 'target');
  const readLabels = getter(HTMLButtonElement, 'labels');
  const readValue = getter(HTMLInputElement, 'value');
  const readKey = getter(KeyboardEvent, 'key');
  const readState = getter(Document, 'readyState');
  const readButton = getter(MouseEvent, 'button');
  const readButtons = getter(MouseEvent, 'buttons');
  const readX = getter(MouseEvent, 'clientX');
  const readY = getter(MouseEvent, 'clientY');
  const readControl = getter(MouseEvent, 'ctrlKey');
  const readShift = getter(MouseEvent, 'shiftKey');
  const readAlt = getter(MouseEvent, 'altKey');
  const readMeta = getter(MouseEvent, 'metaKey');
  const readHref = getter(HTMLAnchorElement, 'href');
  const readFrame = getter(HTMLAnchorElement, 'target');
  const readOrigin = getter(HTMLAnchorElement, 'origin');
  const readHash = getter(HTMLAnchorElement, 'hash');
  const { closest, getAttribute, hasAttribute } = Element.prototype;
  const { startsWith, toLowerCase, trim } = String.prototype;

  // The Navigation API would show the address of a request to scripts of the page, and pages
  // with unsaved input would ask whether to leave. These listeners come first and don't read
  // the event.
  let requesting = false;
  const hideRequest = (event) => {
    if (requesting) apply(stopImmediatePropagation, event, []);
  };
  function hideRequestsIn(view) {
    const { navigation } = view;
    if (navigation) apply(addEventListener, navigation, ['navigate', hideRequest, true]);
    apply(addEventListener, view, ['beforeunload', hideRequest, true]);
  }
  hideRequestsIn(window);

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

  function addressOf(action, parameters) {
    let destination = `creatorcrate-companion:${action}?${secret}`;
    for (let index = 0; index < parameters.length; index += 1) {
      destination += `&${encode(parameters[index])}`;
    }
    return destination;
  }

  /**
   * Asks Companion for something. It answers with a message, if at all. `view` is this window, or
   * that of one of the page's dialogs.
   */
  function requestFrom(view, action, parameters) {
    const destination = addressOf(action, parameters);
    requesting = true;
    try {
      // The page can replace neither `location` nor its methods.
      view.location.assign(destination);
    } finally {
      requesting = false;
    }
  }
  function request(action, ...parameters) {
    requestFrom(window, action, parameters);
  }

  /**
   * Asks with a popup that never opens. A navigation would end one that the user has begun, and a page
   * that is still arriving. Only for what Companion accepts this way, see `Aside` in
   * `settings_entry.rs`.
   */
  function requestAside(action, parameter) {
    apply(openPopup, window, [addressOf(action, [parameter])]);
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

  // ---- Dialogs in windows of their own

  /**
   * Whether `detach` and `openMedia` may open one. This is what Companion has said last, which nobody but
   * the scripts here can read. Companion refuses such a window by itself if this is wrong.
   */
  let dialogsEnabled = detachedDialogs.enabled;
  /** Every change has a greater number than the one before. */
  let dialogsRevision = detachedDialogs.revision;

  function dialogsChanged(detail) {
    const { revision } = detail;
    // Not if it was sent before the latest one.
    if (typeof revision === 'number' && revision >= dialogsRevision) {
      dialogsRevision = revision;
      dialogsEnabled = detail.enabled === true;
    }
    view?.dialogs.update(copyResult(detail.result));
  }

  // ---- Links that open in another window
  //
  // Companion decides once more what may open. Whatever isn't handled here is left to the WebView,
  // which asks Companion as well: links to other sites open in the browser, and nothing else does.

  /** Whether the user has clicked `link` in a way that opens it in another window. */
  function wantsWindow(event, link) {
    const button = apply(readButton, event, []);
    if (button === 1) return true;
    if (button !== 0 || apply(readAlt, event, []) || apply(readMeta, event, [])) return false;
    return apply(readControl, event, []) || apply(readShift, event, [])
      || apply(toLowerCase, apply(readFrame, link, []), []) === '_blank';
  }

  /** Whether `link` leads to a page of CreatorCrate that a window can show. */
  function leadsToPage(link) {
    const written = apply(trim, apply(getAttribute, link, ['href']), []);
    return written !== '' && written !== '#' && !apply(hasAttribute, link, ['download'])
      && !apply(startsWith, apply(readHash, link, []), [HASH]);
  }

  /** Opens the link that `event` is about in another window, if the user wants that. */
  function openInWindow(event) {
    if (!event.isTrusted) return;
    let link = null;
    try {
      link = apply(closest, apply(readTarget, event, []), ['a[href]']);
      if (!link || apply(readOrigin, link, []) !== origin || !wantsWindow(event, link)) return;
    } catch {
      // The document itself, or a link in a drawing.
      return;
    }
    if (leadsToPage(link)) {
      apply(preventDefault, event, []);
      requestAside('window-open', apply(readHref, link, []));
    } else if (nativeDrag) {
      // WebKitGTK follows it in this window, and Companion would take that for the same wish.
      requestAside('window-stay', '');
    }
  }
  // The link that the user has opened the menu of. Companion offers another window for it if this says
  // that it leads to a page.
  let menuLink = null;
  apply(addEventListener, window, ['contextmenu', (event) => {
    menuLink = null;
    if (!event.isTrusted) return;
    try {
      menuLink = apply(closest, apply(readTarget, event, []), ['a[href]']);
    } catch {
      // The document itself.
    }
  }, true]);

  /** The address of that link if it leads to a page of CreatorCrate, or an empty text. */
  function pageOfMenu() {
    try {
      const leads = menuLink && apply(readOrigin, menuLink, []) === origin && leadsToPage(menuLink);
      return leads ? apply(readHref, menuLink, []) : '';
    } catch {
      // A link in a drawing.
      return '';
    }
  }

  /** Answers a question of Companion about the link to `address` by cancelling `event`. */
  function answerAboutLink(event, address) {
    if (address !== '' && pageOfMenu() === address) apply(preventDefault, event, []);
  }

  // WebKitGTK doesn't wait for an answer, so Companion hears it before the menu. It takes a click that it
  // hears nothing about for one in a frame.
  if (nativeDrag) {
    apply(addEventListener, window, ['contextmenu', (event) => {
      if (event.isTrusted) requestAside('menu-opens', pageOfMenu());
    }, true]);
  }

  // The middle button has an event of its own.
  for (const type of ['click', 'auxclick']) apply(addEventListener, window, [type, openInWindow, true]);

  function create(tag, attributes, ...children) {
    const element = document.createElement(tag);
    for (const [name, value] of Object.entries(attributes)) element.setAttribute(name, value);
    element.append(...children);
    return element;
  }

  function createIcon(shape, size, strokeWidth) {
    const icon = document.createElementNS(SVG, 'svg');
    const attributes = {
      viewBox: `0 0 ${size} ${size}`,
      fill: 'none',
      stroke: 'currentColor',
      'stroke-width': strokeWidth,
      'aria-hidden': 'true',
      focusable: 'false',
    };
    for (const [name, value] of Object.entries(attributes)) icon.setAttribute(name, value);
    const path = document.createElementNS(SVG, 'path');
    path.setAttribute('d', shape);
    icon.append(path);
    return icon;
  }

  // ---- Title bar
  //
  // The window has none of the system. On CreatorCrate's pages, the header that they have anyway
  // moves it, and the buttons for it are in the corner above. The login page gets an empty strip,
  // and pages that aren't from CreatorCrate, like the error page of a proxy, get a bar.
  //
  // The window itself never scrolls, because its scroll bar would push the buttons away from the
  // corner. What is below the header does instead, see `lockPage`.
  //
  // On Linux, Companion sees presses in the bar before the page does, and moves the window
  // itself. The sizes here have to be those in `chrome/geometry.rs`.

  const BAR_HEIGHT = 56;
  const LOW_BAR_HEIGHT = 48;
  // The three buttons, with the sizes of Windows 11.
  const CAPTION_WIDTH = 138;
  const BUTTON_WIDTH = 46;
  const BUTTON_HEIGHT = 32;
  /** Between the buttons and what CreatorCrate has next to them. */
  const CAPTION_GAP = 12;
  const RESIZE_EDGE = 4;
  /** How far the pointer moves before a click becomes a drag. */
  const DRAG_DISTANCE = 4;
  const BARS = '.app-header, .mobile-nav-summary, [data-companion-bar]';
  /** Marks what `markScroller` has changed, for the style sheet in `platform/linux.rs`. */
  const SCROLLER = 'data-companion-scroller';
  /** Opens CreatorCrate's menu in the narrow bar. */
  const MENU = '.mobile-nav-toggle';
  const NAME = 'CreatorCrate Companion';

  const lightColors = window.matchMedia('(prefers-color-scheme: light)');
  const forcedColors = window.matchMedia('(forced-colors: active)');
  /** From where on CreatorCrate shows its narrow bar. */
  const narrow = window.matchMedia('(max-width: 1023px)');

  /** Unlike the attribute `style`, this works under every policy. Some error pages forbid it. */
  function setStyles(element, styles) {
    for (const [name, value] of Object.entries(styles)) element.style.setProperty(name, value);
  }

  /** What the elements of the page had before `changeStyles`, by their element and property. */
  const changedStyles = new Map();

  /** Like [`setStyles`], for elements of the page. */
  function changeStyles(element, styles) {
    if (!changedStyles.has(element)) changedStyles.set(element, new Map());
    const before = changedStyles.get(element);
    const { style } = element;
    for (const name of Object.keys(styles)) {
      if (!before.has(name)) before.set(name, [style.getPropertyValue(name), style.getPropertyPriority(name)]);
    }
    setStyles(element, styles);
  }

  function restoreStyles(element) {
    for (const [name, [value, priority]] of changedStyles.get(element) ?? []) {
      element.style.removeProperty(name);
      if (value) element.style.setProperty(name, value, priority);
    }
    changedStyles.delete(element);
    element.removeAttribute(SCROLLER);
  }

  /**
   * Gives a part of the page that scrolls the scroll bar of CreatorCrate's dialogs, or that of the
   * system if the user has a contrast theme. Until `restoreStyles`.
   */
  function markScroller(element) {
    changeStyles(element, {
      'scrollbar-width': 'thin',
      'scrollbar-color': forcedColors.matches ? 'auto' : 'var(--border-strong, #3a4353) transparent',
    });
    element.setAttribute(SCROLLER, '');
  }

  /** CreatorCrate is always dark. Other pages are `foreign` and follow the system. */
  function barColors(foreign) {
    if (forcedColors.matches) {
      const highlight = ['Highlight', 'HighlightText'];
      return {
        surface: 'Canvas',
        text: 'CanvasText',
        border: 'CanvasText',
        focus: 'Highlight',
        idle: ['ButtonFace', 'ButtonText'],
        hover: highlight,
        hoverActive: highlight,
        close: highlight,
        closeActive: highlight,
      };
    }
    // The buttons have the colours of Windows 11.
    const close = ['#c42b1c', '#ffffff'];
    if (foreign && lightColors.matches) {
      return {
        surface: '#f1f4f8',
        text: '#171b22',
        border: '#b3bcca',
        focus: '#2563eb',
        idle: ['transparent', '#1a1a1a'],
        hover: ['rgba(0, 0, 0, 0.05)', '#1a1a1a'],
        hoverActive: ['rgba(0, 0, 0, 0.08)', '#1a1a1a'],
        close,
        closeActive: ['rgba(196, 43, 28, 0.9)', '#ffffff'],
      };
    }
    // The names mean something else on other pages, if anything.
    const token = (name, value) => (foreign ? value : `var(--${name}, ${value})`);
    return {
      surface: token('surface', '#171b22'),
      text: token('text', '#e8ecf1'),
      border: token('border', '#262c37'),
      focus: token('focus-ring', '#58a6ff'),
      idle: ['transparent', '#ffffff'],
      hover: ['rgba(255, 255, 255, 0.06)', '#ffffff'],
      hoverActive: ['rgba(255, 255, 255, 0.04)', '#ffffff'],
      close,
      closeActive: ['rgba(196, 43, 28, 0.9)', 'rgba(255, 255, 255, 0.7)'],
    };
  }

  /** A square with round corners. `x` and `y` are the middle of the line at its top left. */
  function drawSquare(x, y, size, radius) {
    const side = size - 2 * radius;
    const corner = (dx, dy) => `a${radius} ${radius} 0 0 1 ${dx} ${dy}`;
    return `M${x + radius} ${y}h${side}${corner(radius, radius)}v${side}${corner(-radius, radius)}h${-side}${corner(-radius, -radius)}v${-side}${corner(radius, -radius)}z`;
  }

  // The icons of Windows 11. They count in the pixels of the screen, so that their lines are sharp
  // at every scale: `size` is that of the icon and `line` the width of its lines.
  const GLYPHS = {
    __proto__: null,
    minimize: (size, line) => `M0 ${Math.floor(size / 2) + line / 2}h${size}`,
    maximize: (size, line) => drawSquare(line / 2, line / 2, size - line, size / 10),
    restore(size, line) {
      // How far the square behind looks out at the top and on the right.
      const offset = Math.round(size / 5);
      const radius = size / 5;
      const front = drawSquare(line / 2, offset + line / 2, size - offset - line, size / 10);
      return `${front}M${offset} ${line / 2}H${size - line / 2 - radius}a${radius} ${radius} 0 0 1 ${radius} ${radius}V${size - offset}`;
    },
    close: (size, line) => `M${line / 2} ${line / 2}L${size - line / 2} ${size - line / 2}M${size - line / 2} ${line / 2}L${line / 2} ${size - line / 2}`,
  };

  /**
   * One of the buttons that belong to the window. `kind` names its colours while the pointer is
   * on it, and `after` says how many buttons are right of it. Inline styles know no states, so
   * this follows them.
   */
  function createWindowButton(label, glyph, kind, after) {
    const icon = createIcon('', 10, '1');
    const button = create('button', { type: 'button', 'aria-label': label, title: label }, icon);
    setStyles(button, {
      all: 'initial',
      display: 'flex',
      'align-items': 'flex-start',
      'justify-content': 'flex-end',
      'box-sizing': 'border-box',
      flex: 'none',
      width: `${BUTTON_WIDTH}px`,
      height: `${BUTTON_HEIGHT}px`,
      cursor: 'default',
      'forced-color-adjust': 'none',
      'app-region': 'no-drag',
    });
    // The button itself is what gets clicked.
    setStyles(icon, { display: 'block', flex: 'none', overflow: 'visible', 'pointer-events': 'none' });
    let shown = glyph;
    function draw(next = shown) {
      shown = next;
      const scale = window.devicePixelRatio || 1;
      const size = Math.round(10 * scale);
      const line = Math.max(1, Math.floor(scale));
      icon.setAttribute('viewBox', `0 0 ${size} ${size}`);
      icon.setAttribute('stroke-width', line);
      icon.firstChild.setAttribute('d', GLYPHS[shown](size, line));
      // In the middle, but not between two pixels. Only the right edge of the window is on one for
      // sure, and that of the button may not be.
      const right = after * BUTTON_WIDTH * scale;
      const beside = Math.round(right + (BUTTON_WIDTH * scale - size) / 2) - right;
      const above = Math.floor((BUTTON_HEIGHT * scale - size) / 2);
      setStyles(icon, {
        width: `${size / scale}px`,
        height: `${size / scale}px`,
        margin: `${above / scale}px ${beside / scale}px 0 0`,
      });
    }
    let colors = null;
    let hovered = false;
    let pressed = false;
    let focused = false;
    function paint(next = colors) {
      colors = next;
      let state = 'idle';
      if (hovered) state = pressed ? `${kind}Active` : kind;
      const [background, color] = colors[state];
      setStyles(button, {
        background,
        color,
        // Inside, because the button touches the edge of the window.
        outline: focused ? `2px solid ${hovered && forcedColors.matches ? color : colors.focus}` : 'none',
        'outline-offset': '-3px',
      });
    }
    const follow = (type, change) => button.addEventListener(type, () => {
      change();
      paint();
    });
    follow('pointerenter', () => { hovered = true; });
    follow('pointerleave', () => { hovered = false; pressed = false; });
    follow('pointerdown', () => { pressed = true; });
    follow('pointerup', () => { pressed = false; });
    follow('focus', () => { focused = button.matches(':focus-visible'); });
    follow('blur', () => { focused = false; });
    // The pointer doesn't leave a window that is minimized, and the page isn't always told.
    if (glyph === 'minimize') follow('click', () => { hovered = false; });
    document.addEventListener('visibilitychange', () => {
      hovered = false;
      pressed = false;
      paint();
    });
    return { button, draw, paint };
  }

  const minimize = createWindowButton('Minimize', 'minimize', 'hover', 2);
  const maximize = createWindowButton('Maximize', 'maximize', 'hover', 1);
  const closeWindow = createWindowButton('Close', 'close', 'close', 0);
  /** Another monitor may have another scale while the page keeps its size, so `resize` isn't enough. */
  function followScale() {
    for (const { draw } of [minimize, maximize, closeWindow]) draw();
    window.matchMedia(`(resolution: ${window.devicePixelRatio}dppx)`).addEventListener('change', followScale, { once: true });
  }
  followScale();
  const windowButtons = create('div', { role: 'group', 'aria-label': 'Window' }, minimize.button, maximize.button, closeWindow.button);
  setStyles(windowButtons, {
    all: 'initial',
    display: 'flex',
    position: 'fixed',
    top: '0',
    right: '0',
    'z-index': '1005',
    'forced-color-adjust': 'none',
    'app-region': 'no-drag',
  });
  /** Resizes the window. Along the other edges, the system does that outside of the page. */
  const topEdge = create('div', { 'aria-hidden': 'true' });
  setStyles(topEdge, {
    all: 'initial',
    position: 'fixed',
    top: '0',
    // The buttons reach up to the edge of the window.
    right: `${CAPTION_WIDTH}px`,
    left: '0',
    height: `${RESIZE_EDGE}px`,
    'z-index': '1004',
    cursor: 'ns-resize',
    'app-region': 'no-drag',
  });

  // Companion tells once the page is complete. Until then, a window that fills the work area
  // most likely is maximized.
  let maximized = window.innerWidth >= window.screen.availWidth && window.innerHeight >= window.screen.availHeight;

  function showMaximized(value) {
    maximized = value;
    const label = maximized ? 'Restore' : 'Maximize';
    maximize.button.setAttribute('aria-label', label);
    maximize.button.title = label;
    maximize.draw(maximized ? 'restore' : 'maximize');
    // A maximized window can only be moved.
    topEdge.style.display = maximized ? 'none' : 'block';
  }
  showMaximized(maximized);

  /** What the page has at its top: `app`, `login`, `foreign`, or null if that isn't known yet. */
  function findBar() {
    if (document.querySelector('.app-sidebar, .mobile-nav, .app-header:not([hidden])')) return 'app';
    if (document.querySelector('.app-main--centered')) return 'login';
    if (parsed) return 'foreign';
    const ours = (element) => element.matches('.skip-link, .app-shell');
    return [...document.body.children].every(ours) ? null : 'foreign';
  }

  /** The kind that the page has been prepared for, and how to take that back. */
  let bar = null;
  let removeBar = () => {};

  const barHeight = () => (bar === 'login' || bar === 'foreign' ? LOW_BAR_HEIGHT : BAR_HEIGHT);

  /** The part of the page that scrolls, or null while that isn't known. */
  function scroller() {
    if (bar === 'foreign') return document.body;
    return bar ? document.querySelector('.app-main') : null;
  }

  /** For pages without CreatorCrate's navigation. */
  function addLowBar(kind) {
    const element = create('div', { 'data-companion-bar': '' });
    setStyles(element, {
      all: 'initial',
      display: 'flex',
      'align-items': 'center',
      position: 'fixed',
      inset: '0 0 auto',
      height: `${LOW_BAR_HEIGHT}px`,
      padding: `0 ${CAPTION_WIDTH + CAPTION_GAP}px 0 1rem`,
      'box-sizing': 'border-box',
      overflow: 'hidden',
      'font-family': 'system-ui, sans-serif',
      'font-size': '0.8125rem',
      'font-weight': '600',
      'line-height': '1.4',
      'white-space': 'nowrap',
      cursor: 'default',
      'user-select': 'none',
      'z-index': '1003',
      'forced-color-adjust': 'none',
    });
    // The login page says itself what it is.
    if (kind === 'foreign') element.append(NAME);
    document.documentElement.append(element);
    return () => element.remove();
  }

  /**
   * `body` scrolls on pages that aren't from CreatorCrate. It has to be as wide as the window then,
   * so whatever space it had around itself goes inside.
   */
  function fitBody() {
    const { body } = document;
    const { scrollLeft, scrollTop } = body;
    restoreStyles(body);
    const own = getComputedStyle(body);
    const inside = (side) => {
      const space = parseFloat(own.getPropertyValue(`margin-${side}`)) + parseFloat(own.getPropertyValue(`padding-${side}`));
      return `${Math.max(0, space || 0)}px`;
    };
    changeStyles(body, {
      ...(own.position === 'static' && { position: 'relative' }),
      padding: `${inside('top')} ${inside('right')} ${inside('bottom')} ${inside('left')}`,
      margin: `${LOW_BAR_HEIGHT}px 0 0`,
      'box-sizing': 'border-box',
      width: 'auto',
      'min-width': '0',
      'max-width': 'none',
      height: `calc(100vh - ${LOW_BAR_HEIGHT}px)`,
      'min-height': '0',
      'max-height': 'none',
      overflow: 'auto',
    });
    markScroller(body);
    body.scrollTo({ left: scrollLeft, top: scrollTop, behavior: 'instant' });
  }

  /** How wide the scroll bar next to CreatorCrate's content is. */
  let gutter = 0;
  /** The column that this is about. */
  let column = null;
  const columnSize = new ResizeObserver(() => {
    gutter = column.offsetWidth - column.clientWidth;
    if (bar === 'app' && !printing) fitHeader();
  });

  /** The window stays as it is, and what is below the bar scrolls. */
  function lockPage() {
    changeStyles(document.documentElement, { height: '100%', overflow: 'hidden', 'scrollbar-gutter': 'auto' });
    if (bar === 'foreign') {
      if (changedStyles.has(document.body)) markScroller(document.body);
      else fitBody();
      return;
    }
    changeStyles(document.body, { height: '100%', overflow: 'hidden' });
    const found = scroller();
    if (!found) return;
    // The narrow bar takes its own place above.
    const covered = bar === 'login' || !narrow.matches;
    changeStyles(found, {
      position: 'relative',
      top: covered ? `${barHeight()}px` : '0',
      height: `calc(100vh - ${barHeight()}px)`,
      'min-height': '0',
      'overflow-y': 'auto',
      // CreatorCrate keeps this distance to what sticks to the top, which now is below the bar.
      '--shell-header-height': '0px',
    });
    markScroller(found);
    // Its height is fixed now, so what is in it has to be kept from shrinking. The login page has a
    // smaller minimum than it needs.
    const main = found.querySelector(':scope > main');
    if (main) changeStyles(main, { flex: '1 0 auto' });
    if (column === found) return;
    columnSize.disconnect();
    column = found;
    columnSize.observe(column);
  }

  /**
   * CreatorCrate's header, as wide as the window so that all of it moves that. Its title stays
   * where it was, above the content.
   */
  function fitHeader() {
    const header = document.querySelector('.app-header');
    if (!header) return;
    const rail = 'var(--shell-sidebar-collapsed, 64px)';
    const beside = `(100vw - ${rail} - ${gutter}px - var(--page-width, 1200px)) / 2`;
    changeStyles(header, {
      position: 'fixed',
      top: '0',
      right: '0',
      left: rail,
      width: 'auto',
      'max-width': 'none',
      height: `${BAR_HEIGHT}px`,
      'padding-right': `${CAPTION_WIDTH + CAPTION_GAP}px`,
      'padding-left': `calc(max(0px, ${beside}) + var(--space-xl, 1.5rem))`,
      cursor: 'default',
      'user-select': 'none',
    });
  }

  /** CreatorCrate shows one of its two bars, depending on the width of the window. */
  function fitAppBars() {
    fitHeader();
    const summary = document.querySelector('.mobile-nav-summary');
    if (!summary) return;
    // The open menu scrolls next to the page.
    const list = document.querySelector('.mobile-nav-primary');
    if (list) markScroller(list);
    changeStyles(summary, {
      'padding-right': `${CAPTION_WIDTH + CAPTION_GAP}px`,
      'padding-left': 'min(calc(var(--space-lg, 1rem) + 5px), 4vw)',
      gap: '0.5rem',
      'user-select': 'none',
    });
    const toggle = summary.querySelector(MENU);
    if (toggle) setStyles(toggle, { 'app-region': 'no-drag' });
    if (nativeDrag) {
      // There, only the button itself still opens the menu.
      setStyles(summary, { cursor: 'default' });
      if (toggle) setStyles(toggle, { cursor: 'pointer' });
    }
  }

  // CreatorCrate shows its name while one of its menus is open. Neither has the space for ours in
  // one line, and the bars don't grow with the text, so that doesn't grow beyond their height.
  const BRANDS = [
    ['.app-sidebar-brand', 'min(1rem, 18px)'],
    // Next to the logo, `Menu` and the buttons.
    ['.mobile-nav-brand', `clamp(9px, (100vw - ${CAPTION_WIDTH + CAPTION_GAP}px - 62px - 3.7rem) / 6.5, min(1rem, 18px))`],
  ];

  function nameMenus() {
    for (const [selector, size] of BRANDS) {
      const brand = document.querySelector(selector);
      // The user can give CreatorCrate another name, which then stays.
      if (!brand || !['CreatorCrate', NAME].includes(brand.textContent.trim())) continue;
      if (brand.textContent !== NAME) brand.textContent = NAME;
      changeStyles(brand, { 'font-size': size, 'line-height': '1.2', 'white-space': 'normal' });
    }
  }

  let printing = false;

  /**
   * Adds whatever is missing. Runs while the page is still arriving, so that it never is shown
   * without a title bar.
   */
  function placeBar() {
    const root = document.documentElement;
    if (!document.body || printing) return;
    const kind = findBar();
    if (kind !== bar) {
      removeBar();
      for (const element of [...changedStyles.keys()]) restoreStyles(element);
      bar = kind;
      removeBar = kind === 'login' || kind === 'foreign' ? addLowBar(kind) : () => {};
    }
    const colors = barColors(kind === 'foreign');
    if (kind) lockPage();
    if (kind === 'app') {
      fitAppBars();
      nameMenus();
    }
    const lowBar = root.querySelector(':scope > [data-companion-bar]');
    if (lowBar) {
      const page = forcedColors.matches ? 'Canvas' : 'var(--bg, #0d0f13)';
      setStyles(lowBar, {
        background: kind === 'login' ? page : colors.surface,
        color: colors.text,
        'border-bottom': kind === 'login' ? 'none' : `1px solid ${colors.border}`,
      });
    }
    for (const { paint } of [minimize, maximize, closeWindow]) paint(colors);
    // Outside of `body`, whose content CreatorCrate may replace, and last in the tab order.
    if (windowButtons.parentNode !== root) root.append(windowButtons);
    if (!nativeDrag && topEdge.parentNode !== root) root.append(topEdge);

    // The system moves the window by these parts, without a request. It then also takes presses
    // on anything that lies above them, so this is only for as long as requests have to wait.
    const byItself = !nativeDrag && !isComplete() && !document.querySelector('dialog:modal');
    for (const element of document.querySelectorAll(BARS)) {
      if (byItself) element.style.setProperty('app-region', 'drag');
      else element.style.removeProperty('app-region');
    }
  }

  // On paper, everything has to be there and not only what the window shows.
  window.addEventListener('beforeprint', () => {
    printing = true;
    for (const element of [...changedStyles.keys()]) restoreStyles(element);
    removeBar();
    bar = null;
    windowButtons.remove();
    topEdge.remove();
  });
  window.addEventListener('afterprint', () => {
    printing = false;
    placeBar();
  });

  // The page's own scripts, and those below, remember how far the window was scrolled and go back
  // there. That now has to mean the part that scrolls.
  for (const [name, property] of [['scrollX', 'scrollLeft'], ['pageXOffset', 'scrollLeft'], ['scrollY', 'scrollTop'], ['pageYOffset', 'scrollTop']]) {
    Object.defineProperty(window, name, { configurable: true, enumerable: true, get: () => scroller()?.[property] ?? 0 });
  }
  for (const name of ['scroll', 'scrollTo', 'scrollBy']) {
    window[name] = (...parameters) => scroller()?.[name](...parameters);
  }

  // The browser does the same after a reload or when going back, but only for the window.
  const positionKey = () => `${KEY}-scroll:${window.navigation?.currentEntry?.key ?? address()}`;
  window.addEventListener('pagehide', () => {
    try {
      window.sessionStorage.setItem(positionKey(), String(window.scrollY));
    } catch {
      // The page then starts at its top.
    }
  });
  /** Where the page was before it was loaded again, until it is there or the user scrolls. */
  let position = 0;
  function restorePosition() {
    const element = scroller();
    if (!position || !element) return;
    element.scrollTo({ top: position, behavior: 'instant' });
    if (Math.abs(element.scrollTop - position) < 1) position = 0;
  }
  function readPosition() {
    try {
      const [{ type }] = window.performance.getEntriesByType('navigation');
      if (type === 'reload' || type === 'back_forward') position = Number(window.sessionStorage.getItem(positionKey())) || 0;
    } catch {
      // As above.
    }
  }
  for (const type of ['wheel', 'pointerdown', 'keydown']) {
    window.addEventListener(type, () => { position = 0; }, { capture: true, passive: true });
  }

  // Keys scroll whatever has the focus or was clicked, and otherwise the window. As that can't,
  // they have to be passed on.
  let clickedInside = false;
  window.addEventListener('pointerdown', (event) => {
    clickedInside = event.target instanceof Node && Boolean(scroller()?.contains(event.target));
  }, true);
  window.addEventListener('keydown', (event) => {
    const element = scroller();
    if (!element || event.defaultPrevented || event.ctrlKey || event.altKey || event.metaKey) return;
    const { activeElement } = document;
    const nothing = !activeElement || activeElement === document.body;
    // On a link in the menu, these keys do nothing else.
    if (nothing ? clickedInside : activeElement.localName !== 'a' || element.contains(activeElement)) return;
    if (document.querySelector('dialog:modal')) return;
    const page = element.clientHeight * 0.875;
    const distances = {
      __proto__: null,
      ArrowUp: -40,
      ArrowDown: 40,
      PageUp: -page,
      PageDown: page,
      ' ': event.shiftKey ? -page : page,
      Home: -element.scrollHeight,
      End: element.scrollHeight,
    };
    if (!(event.key in distances)) return;
    event.preventDefault();
    element.scrollBy({ top: distances[event.key] });
  });

  // Any request, even though Companion cancels it, ends a page that is still arriving: the rest
  // of its text and its deferred scripts would be missing. Images and later scripts aren't
  // affected. Only closing the window doesn't have to wait.
  const isComplete = () => apply(readState, document, []) === 'complete';
  let parsed = apply(readState, document, []) !== 'loading';
  /** What the user has asked for in the meantime. */
  let waiting = null;
  // First of all, so that the page can't keep the event to itself. Not `once`, because one that the
  // page has forged would use that up.
  apply(addEventListener, window, ['DOMContentLoaded', (event) => {
    if (!event.isTrusted) return;
    parsed = true;
    if (waiting) apply(defer, window, [changeWaiting, 0]);
  }, true]);

  function changeWaiting() {
    const action = waiting;
    waiting = null;
    if (action) request(action);
  }

  function changeWindow(action) {
    waiting = action;
    // Not from "interactive" on, because deferred scripts may still be missing then.
    if (parsed || isComplete()) changeWaiting();
  }

  onUserClick(minimize.button, () => changeWindow('window-minimize'));
  onUserClick(maximize.button, () => changeWindow('window-maximize-toggle'));
  onUserClick(closeWindow.button, () => request('window-close'));

  /** The bar that `event` is about, unless it is about something in the bar that does more. */
  function barOf(event) {
    try {
      const target = apply(readTarget, event, []);
      const found = apply(closest, target, [BARS]);
      return found && !apply(closest, target, ['a, button, input, select, textarea']) ? found : null;
    } catch {
      // The document itself.
      return null;
    }
  }

  // Where the button was pressed in the bar, until it moves far enough or is up again.
  let pressedAt = null;
  /** The last press has become a drag, so it isn't a click. */
  let dragged = false;
  apply(addEventListener, window, ['mousedown', (event) => {
    pressedAt = null;
    dragged = false;
    if (!event.isTrusted || apply(readButton, event, []) !== 0) return;
    if (apply(readTarget, event, []) === topEdge) {
      event.preventDefault();
      if (isComplete()) request('window-resize-n');
      return;
    }
    const pressed = barOf(event);
    if (!pressed) return;
    pressedAt = { __proto__: null, x: apply(readX, event, []), y: apply(readY, event, []) };
    // Like in any title bar, the focus stays where it is.
    if (!apply(closest, pressed, ['summary'])) event.preventDefault();
  }, true]);
  apply(addEventListener, window, ['mousemove', (event) => {
    if (!pressedAt || !event.isTrusted) return;
    if (!(apply(readButtons, event, []) & 1)) {
      pressedAt = null;
      return;
    }
    const x = apply(readX, event, []) - pressedAt.x;
    const y = apply(readY, event, []) - pressedAt.y;
    if (x * x + y * y <= DRAG_DISTANCE * DRAG_DISTANCE) return;
    pressedAt = null;
    dragged = true;
    // Where `nativeDrag` is set, the press hasn't been in a part that moves the window.
    if (!nativeDrag && isComplete()) request('window-drag');
  }, true]);
  apply(addEventListener, window, ['mouseup', () => { pressedAt = null; }, true]);
  // The logo would be dragged away otherwise.
  apply(addEventListener, window, ['dragstart', (event) => {
    if (barOf(event)) event.preventDefault();
  }, true]);
  apply(addEventListener, window, ['click', (event) => {
    // Clicks by the keyboard have no `detail`.
    if (dragged && event.detail > 0 && barOf(event)) event.preventDefault();
    dragged = false;
  }, true]);
  apply(addEventListener, window, ['dblclick', (event) => {
    if (nativeDrag || !event.isTrusted || apply(readButton, event, []) !== 0 || !barOf(event)) return;
    if (!apply(closest, apply(readTarget, event, []), [MENU])) changeWindow('window-maximize-toggle');
  }, true]);
  for (const query of [lightColors, forcedColors, narrow]) query.addEventListener('change', placeBar);
  window.addEventListener('load', () => {
    placeBar();
    // By now, the page has all of its styles.
    if (bar === 'foreign') fitBody();
    restorePosition();
  });
  window.addEventListener('resize', () => {
    if (bar === 'foreign' && !printing) fitBody();
  });

  // ---- Navigation entry

  function createEntry(prefix) {
    // CreatorCrate uses the same label class in both menus.
    const label = create('span', { class: 'app-nav-child-label' }, TITLE);
    const link = create(
      'a',
      { class: `${prefix}-child-link`, 'data-nav-key': KEY, href: HASH },
      createIcon('M3 5h18v14H3zM3 9h18M7 5v4', 24, '2'),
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

  /** The switch for the dialogs that open in windows of their own, in all windows of CreatorCrate. */
  function createDialogsSection() {
    // A click on one of these is one on the button.
    const part = (styles, ...children) => create('span', { 'aria-hidden': 'true', style: `pointer-events: none; ${styles}` }, ...children);
    const label = create('span', { style: 'flex: 1 1 9rem; min-width: 0; overflow-wrap: anywhere; pointer-events: none' }, 'Open dialogs in separate windows');
    const state = part('min-width: 1.75rem; font-weight: 600');
    // With a contrast theme, only borders keep a colour of their own.
    const thumb = part('box-sizing: border-box; width: 1rem; height: 1rem; border: 0.5rem solid; border-radius: 50%');
    const track = part('box-sizing: border-box; display: flex; align-items: center; width: 2.75rem; height: 1.5rem; padding: 0.1875rem; border: 1px solid; border-radius: 999px', thumb);
    const toggle = create('button', {
      type: 'button',
      role: 'switch',
      class: 'button button-secondary',
      'aria-describedby': 'companion-dialogs-hint',
      style: 'display: flex; flex-wrap: wrap; justify-content: flex-start; gap: 0.5rem 0.75rem; box-sizing: border-box; width: 100%; min-height: 2.75rem; padding: 0.5rem 0.8rem; color: var(--text); text-align: start; white-space: normal',
    }, label, part('display: flex; align-items: center; gap: 0.5rem', track, state));
    const hint = createText('When this is on, Manage Categories, Video Preview and the Unified Viewer open in separate windows. When it is off, they open in the page. A change applies the next time a dialog opens, and doesn’t close windows that are already open.');
    hint.id = 'companion-dialogs-hint';
    const answer = createAnswer();
    const { element } = createSection('Dialogs', toggle, hint, answer.element);
    let pending = false;
    let shown = null;

    function setPending(value) {
      pending = value;
      setBusy(element, value, []);
    }

    // Nothing changes here before Companion has saved it.
    function switchDialogs() {
      if (pending) return;
      setPending(true);
      answer.say('');
      request('detached-dialogs', dialogsEnabled ? 'false' : 'true');
    }
    onUserClick(toggle, switchDialogs);

    /** `result` is from [`copyResult`]. */
    function update(result) {
      const changed = shown !== null && shown !== dialogsEnabled;
      shown = dialogsEnabled;
      toggle.setAttribute('aria-checked', String(shown));
      state.textContent = shown ? 'On' : 'Off';
      const color = shown ? 'var(--success, currentcolor)' : 'var(--muted, currentcolor)';
      setStyles(track, { color, 'justify-content': shown ? 'flex-end' : 'flex-start' });
      setStyles(state, { color });
      if (pending && result) {
        setPending(false);
        if (result.ok) answer.say(shown ? 'Dialogs open in separate windows from now on.' : 'Dialogs open in the page from now on.');
        else answer.say(result.text, false);
      } else if (changed) {
        // In another window. What this one has said is out of date.
        answer.say('');
      }
    }
    update(null);
    return { element, update };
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
    const dialogs = createDialogsSection();
    const cleared = `the saved install URL, any login saved in ${passwordStorage}, Companion’s window preferences${mappings ? ', the folder mappings' : ''}, Social Poster’s permissions and downloads, and Companion’s sign-in, cookies and cache for CreatorCrate`;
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
        dialogs.element,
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
    return { element, pages, reset, say: answer.say, savedLogin, dialogs, handler, mappings, socialHandler, socialTrust, confirmations };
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
    // CreatorCrate may change its headings meanwhile, and then they stay as they are.
    const headings = hasShell ? [...document.querySelectorAll('.app-section-title, .mobile-nav-section')] : [];
    const before = headings.map((it) => it.textContent);
    let heading = null;
    function setHeading(text) {
      headings.forEach((element, index) => {
        if (heading === null || element.textContent === heading) element.textContent = text ?? before[index];
      });
      heading = text;
    }
    undo.push(() => setHeading(null));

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

    view = { ...content, main, undo, hideContent, setHeading, scrollY: 0, resetting: false, closing: false };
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
    view.setHeading(page === 'permissions' ? PERMISSIONS_TITLE : TITLE);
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
    // Companion may have seen the address and changed the title before this has told it anything.
    toldTitle = null;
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
        style: `position: fixed; inset: calc(${barHeight()}px + 0.5rem) 1rem auto; width: auto; max-width: 44rem; height: auto; margin: 0 auto; padding: 0; border: 0; overflow: visible; background: none; z-index: 2147483647; pointer-events: none; display: flex; flex-direction: column; gap: 0.75rem`,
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

  window.addEventListener(channel, (event) => {
    const { detail } = event;
    switch (detail.type) {
      case 'open': return open();
      case 'resetFailed': return resetFailed(asText(detail.message));
      case 'handler': return view?.handler.update(detail);
      case 'mappings': return view?.mappings?.update(detail);
      case 'socialHandler': return view?.socialHandler.update(detail);
      case 'socialTrust': return view?.socialTrust.update(detail);
      case 'savedLogin': return savedLoginChanged(detail);
      case 'detachedDialogs': return dialogsChanged(detail);
      case 'linkFailed': return linkFailed(asText(detail.message));
      case 'windowState': return showMaximized(detail.maximized === true);
      case 'linkMenu': return answerAboutLink(event, asText(detail.address));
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

  // ---- Title of the window
  //
  // The system shows it in the taskbar, and Companion puts its own name behind it.

  /** Far more than any title has room for. */
  const TITLE_LENGTH = 300;
  /** What Companion was told last, or null. */
  let toldTitle = null;
  let titleIsDue = false;

  /** CreatorCrate's and those of a proxy. */
  function isErrorPage() {
    const [navigation] = window.performance.getEntriesByType('navigation');
    return navigation?.responseStatus >= 400 || Boolean(document.querySelector('.error-page'));
  }

  /** The heading of the page, or an empty text if the window should only have the name of Companion. */
  function findTitle() {
    if (bar !== 'app' || view || wantedPage() || isErrorPage()) return '';
    const heading = document.querySelector('h1.app-section-title')?.textContent ?? '';
    return (heading.trim() || document.title).slice(0, TITLE_LENGTH);
  }

  function tellTitle() {
    titleIsDue = false;
    const title = findTitle();
    if (title === toldTitle) return;
    toldTitle = title;
    requestAside('window-title', title);
  }

  /**
   * After something has changed, but not for each of many changes. This can't wait for the page to be
   * drawn, which it isn't while the window is minimized.
   */
  function tellTitleSoon() {
    if (titleIsDue) return;
    titleIsDue = true;
    apply(defer, window, [tellTitle, 150]);
  }
  // The page as it was, after going back. Companion has forgotten its title.
  apply(addEventListener, window, ['pageshow', ({ persisted }) => {
    if (!persisted) return;
    toldTitle = null;
    tellTitle();
  }]);

  // ---- Page life cycle

  function update() {
    placeBar();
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
    if (started) return;
    started = true;
    arriving.disconnect();
    update();
    tellTitle();
    // The menu opens and closes on hover, on focus, and while these attributes carry its
    // state over from the previous page.
    for (const type of ['pointerover', 'pointerout', 'focusin', 'focusout', 'transitionrun']) {
      document.addEventListener(type, (event) => {
        if (event.target instanceof Element && event.target.closest('.app-sidebar')) schedule();
      });
    }
    new MutationObserver(() => {
      schedule();
      tellTitleSoon();
    }).observe(document.documentElement, {
      childList: true,
      subtree: true,
      // `open` is that of dialogs.
      attributeFilter: ['data-shell-navigation-continuity', 'data-shell-navigation-submenu', 'open'],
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
    readPosition();
    restorePosition();
  }

  const arriving = new MutationObserver(placeBar);
  if (document.readyState === 'loading') {
    // Called after each part of the page, before it is drawn. There may be no element yet.
    arriving.observe(document, { childList: true, subtree: true, attributeFilter: ['open'] });
    // Neither can the page keep this to itself, nor start it too early.
    apply(addEventListener, window, ['DOMContentLoaded', (event) => {
      if (event.isTrusted) start();
    }, true]);
  } else {
    start();
  }

  const isEnabled = () => dialogsEnabled;
  detach({ channel, nativeDrag, margins: dialogMargins, requestFrom, hideRequestsIn, isComplete, openInWindow, isEnabled });
  openMedia({ channel, requestFrom, hideRequestsIn, isComplete, isEnabled });
}
