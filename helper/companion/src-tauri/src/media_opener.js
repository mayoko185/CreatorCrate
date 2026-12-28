// Shows the video preview and the viewer of CreatorCrate in windows of their own, see `media.rs`. This is
// the part in `main`, and `media.js` the one in such a window.
//
// It runs right after `detached.js` and gets the same tools. When the page opens one of both dialogs,
// this writes down what it is about to show, hands that to a window without any tie to `main`, and closes
// the dialog in the page again. Nothing but text goes there: no element, no function and no object of
// this page, because all of them would stop working with it.
//
// Until the window says that it shows something, the page goes on as if its dialog was open, hidden.
// Whatever goes wrong before that, the dialog opens in the page, like in a browser. While `isEnabled` says
// that the user wants that anyway, none of this begins.
({ channel, requestFrom, hideRequestsIn, isComplete, isEnabled }) => {
  const VIDEO = 'asset-video-preview-dialog';
  const VIEWER = 'unified-viewer-dialog';
  /** For Companion's answer, and for the window with everything in it, from the click on. */
  const PATIENCE = { answer: 1500, shown: 9000 };
  /** How long a navigation of `main` may take before a window may end it. */
  const LEAVING_FOR = 3000;
  const HEXADECIMAL = '0123456789abcdef';

  // From before the page could replace them. `showModal` is the one of `detached.js`, which opens both of
  // these dialogs in the page.
  const { apply } = Reflect;
  const defer = window.setTimeout;
  const openWindow = window.open;
  const randomValues = Crypto.prototype.getRandomValues;
  const crypto = window.crypto;
  const { addEventListener } = EventTarget.prototype;
  const { showModal, close: closeDialog } = HTMLDialogElement.prototype;
  const { getElementById, querySelectorAll } = Document.prototype;
  const { origin } = window.location;
  const listen = (target, type, listener, options) => apply(addEventListener, target, [type, listener, options]);
  const ask = (action, parameters) => requestFrom(window, action, parameters);

  /**
   * Both dialogs as the server has sent them. The scripts of the page mark what they have handled, and
   * move parts of the viewer around, which must not get into another document. They all wait until the
   * page has been parsed, and this event comes before them.
   */
  const shells = new Map();
  listen(document, 'readystatechange', () => {
    if (document.readyState !== 'interactive') return;
    for (const id of [VIDEO, VIEWER]) {
      const dialog = apply(getElementById, document, [id]);
      if (dialog) shells.set(id, dialog.outerHTML);
    }
  });

  let leavingUntil = 0;
  /** The user's last click was on a link that shows no other page: a file, or a program of the system. */
  let staysHere = false;
  // Not for requests, which are hidden from everybody.
  listen(window, 'beforeunload', () => {
    if (!staysHere) leavingUntil = performance.now() + LEAVING_FOR;
  });

  /** The dialog that is about to get a window. */
  let pending = null;
  /** What the user has clicked or pressed a key on, only while that is being handled. */
  let used = null;
  for (const type of ['click', 'keydown']) {
    listen(window, type, (event) => {
      if (!event.isTrusted) return;
      // The user no longer wants what they are waiting for.
      if (event.key === 'Escape' && pending) abandon(pending);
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

  // ---- What the page is about to show

  function describeVideo(dialog) {
    const src = dialog.querySelector('[data-asset-video-preview-slot] video')?.getAttribute('src');
    if (!src) return null;
    return {
      src,
      title: dialog.querySelector('[data-asset-video-preview-title]')?.textContent ?? '',
      href: dialog.querySelector('[data-asset-video-preview-details]')?.getAttribute('href') ?? '',
    };
  }

  /** The controller has its new session before it opens the dialog. */
  function describeViewer(dialog) {
    const state = dialog.__creatorCrateUnifiedViewer?.getState();
    if (!state?.open) return null;
    const { comic, source, reader } = state;
    if (!comic) return { source: { ...source, initialKey: state.key }, autoplay: true };
    return {
      comic: {
        projectId: comic.projectId,
        assetId: comic.assetId,
        key: source.key,
        label: source.label,
        title: dialog.querySelector('[data-unified-viewer-title]')?.textContent ?? '',
        filename: source.context?.filename ?? undefined,
        projectName: source.context?.projectName ?? undefined,
        detailsUrl: source.context?.detailsUrl ?? undefined,
        sourceRevision: comic.sourceRevision ?? undefined,
      },
      reader: { direction: reader.direction, layout: reader.layout, alignment: reader.alignment },
    };
  }

  function describe(dialog) {
    const shell = shells.get(dialog.id);
    const shown = dialog.id === VIDEO ? describeVideo(dialog) : describeViewer(dialog);
    if (!shell || !shown) return null;
    const styles = [...apply(querySelectorAll, document, ['link[rel="stylesheet"]'])]
      .filter((link) => new URL(link.href).origin === origin)
      .map((link) => ({ href: link.href, media: link.media }));
    const [html, body] = [document.documentElement, document.body];
    return {
      id: dialog.id,
      shell,
      styles,
      lang: html.lang,
      classes: [html.className, [...body.classList].filter((name) => name !== 'app-dialog-open').join(' ')],
      ...shown,
    };
  }

  // ---- From the click to the window

  HTMLDialogElement.prototype.showModal = function showModalOnItsOwn() {
    if (pending && this === pending.dialog) abandon(pending);
    const wanted = isEnabled() && used && isComplete() && performance.now() >= leavingUntil && [VIDEO, VIEWER].includes(this.id)
      && this.isConnected && !this.open && this.ownerDocument === document
      && getComputedStyle(document.body).display !== 'none';
    let snapshot = null;
    if (wanted) {
      try {
        snapshot = describe(this);
      } catch {
        // The page has changed in a way that nobody knows here.
      }
    }
    if (snapshot) begin(this, snapshot);
    else apply(showModal, this, []);
  };

  function begin(dialog, snapshot) {
    if (pending) abandon(pending);
    const session = { dialog, snapshot, nonce: newNonce(), opened: null, armed: false, handed: false, styles: [] };
    pending = session;
    // The page goes on as if it was open.
    for (const [element, styles] of [
      [dialog, { visibility: 'hidden', 'pointer-events': 'none', position: 'fixed' }],
      [document.documentElement, { cursor: 'progress' }],
    ]) {
      for (const [name, value] of Object.entries(styles)) {
        session.styles.push([element, name, element.style.getPropertyValue(name)]);
        element.style.setProperty(name, value);
      }
    }
    dialog.setAttribute('open', '');
    // By then, the page has begun to play. Only one of both may be heard, and may go on.
    apply(defer, window, [() => {
      if (pending !== session) return;
      dialog.querySelector('video')?.pause();
      const playback = dialog.__creatorCrateUnifiedViewer?.playback;
      if (snapshot.source && playback) {
        snapshot.autoplay = playback.getState().playing;
        playback.pause();
      }
    }, 0]);
    const waitAtMost = (time, isDone) => apply(defer, window, [() => {
      if (pending === session && !isDone()) stayInPage(session);
    }, time]);
    waitAtMost(PATIENCE.answer, () => session.armed);
    waitAtMost(PATIENCE.shown, () => false);
    ask('media-arm', [session.nonce, dialog.id]);
  }

  function forget(session) {
    pending = null;
    session.opened = null;
    for (const [element, name, value] of session.styles) element.style.setProperty(name, value);
  }

  /** The page hears of the end of its dialog as if the user had closed it. */
  function closeInPage(session) {
    forget(session);
    if (session.dialog.open) apply(closeDialog, session.dialog, []);
  }

  function abandon(session) {
    if (performance.now() >= leavingUntil) ask('media-cancel', [session.nonce]);
    closeInPage(session);
  }

  /** There is no window, so the dialog opens like in a browser. */
  function stayInPage(session) {
    const { dialog, nonce, snapshot } = session;
    forget(session);
    if (performance.now() >= leavingUntil) ask('media-cancel', [nonce]);
    if (!dialog.open) return;
    dialog.removeAttribute('open');
    apply(showModal, dialog, []);
    // The page has set the focus while nobody could see the dialog, so that was lost. WebKitGTK doesn't
    // always set it by itself.
    if (!dialog.contains(document.activeElement)) dialog.querySelector('[data-dialog-close]')?.focus({ preventScroll: true });
    dialog.querySelector('video')?.play().catch(() => {});
    if (snapshot.source && snapshot.autoplay) dialog.__creatorCrateUnifiedViewer?.playback.play();
  }

  /** Gives the window its document and the text, and lets go of it. */
  function handOver(session) {
    const { opened: view, nonce, snapshot } = session;
    session.handed = true;
    const target = view.document;
    // The empty document of a new window is in quirks mode. It gets the address of this page as well,
    // which WebKitGTK compares with the one that Companion's style sheet is for.
    target.open();
    target.write(`<!DOCTYPE html><html><head><base href="${origin}/"></head><body></body></html>`);
    target.close();
    hideRequestsIn(view);
    const note = target.createElement('meta');
    note.name = 'companion-media';
    note.content = JSON.stringify(snapshot);
    target.head.append(note);
    view.opener = null;
    requestFrom(view, 'media-hand-over', [nonce]);
    session.opened = null;
  }

  listen(window, channel, ({ detail }) => {
    const session = pending;
    if (!session || detail.dialog !== session.dialog.id) return;
    if (detail.type === 'mediaArmed' && !session.armed) {
      session.armed = true;
      session.opened = apply(openWindow, window, [`about:blank#${session.nonce}`, '', 'popup']);
      if (!session.opened) stayInPage(session);
    } else if (detail.type === 'mediaOpened' && !session.handed) {
      if (detail.opened !== true || !session.opened) {
        stayInPage(session);
        return;
      }
      try {
        handOver(session);
      } catch {
        stayInPage(session);
      }
    } else if (detail.type === 'mediaShown') {
      if (detail.shown === true) closeInPage(session);
      else stayInPage(session);
    }
  });
}
