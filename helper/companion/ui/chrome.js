// The header of a window without a title bar, see `chrome.css` and `src-tauri/src/chrome`.
//
// On Windows, the window is transparent and this page draws a card into it. Companion has set the
// classes for that before anything was drawn.
//
// On Linux, Companion sees presses in the header before the page does, and moves the window
// itself. It only needs to know where the header is.

// Used directly because `withGlobalTauri` would also add its API to CreatorCrate's pages.
const { invoke } = window.__TAURI_INTERNALS__;

/** What reacts to a press itself, so that it never moves the window. A group includes its gaps. */
const CONTROLS = 'button, a, input, select, textarea, [role="group"]';
/** The same as in `src-tauri/src/media.js`. */
const ICONS = {
  maximize: 'M6 6h12v12H6z',
  restore: 'M9 9V5h10v10h-4M5 9h10v10H5z',
};

// Dialogs inside of the page have a header, too.
const header = document.querySelector('.dialog-shell > .app-dialog-header');
// Not every header has these two.
const minimizeButton = header.querySelector('[data-chrome="minimize"]');
const maximizeButton = header.querySelector('[data-chrome="maximize"]');
const edge = document.querySelector('.resize-north');
const dark = window.matchMedia('(prefers-color-scheme: dark)');
const contrast = window.matchMedia('(forced-colors: active)');

let nativeDrag = false;

/** Whether the window shows a card with space around it. Tells whether that is a change. */
function float(floating) {
  const { classList } = document.documentElement;
  if (classList.contains('floating-card') === floating) return false;
  classList.toggle('floating-card', floating);
  return true;
}

/** The button says what it does next. */
function showMaximized(maximized) {
  if (!maximizeButton) return;
  const label = maximized ? 'Restore' : 'Maximize';
  if (maximizeButton.title === label) return;
  maximizeButton.title = label;
  maximizeButton.setAttribute('aria-label', label);
  maximizeButton.querySelector('path').setAttribute('d', maximized ? ICONS.restore : ICONS.maximize);
}

function rect(node) {
  const { x, y, width, height } = node.getBoundingClientRect();
  return { x, y, width, height };
}

// Only the latest layout counts, so one more request is enough however often it changes.
let running = false;
let again = false;

async function sync() {
  again = true;
  if (running) return;
  running = true;
  while (again) {
    again = false;
    try {
      const frame = await invoke('sync_window_chrome', {
        layout: {
          viewportWidth: window.innerWidth,
          header: rect(header),
          controls: [...header.querySelectorAll(CONTROLS)].map(rect),
        },
        appearance: { dark: dark.matches, contrast: contrast.matches },
      });
      nativeDrag = frame.nativeDrag;
      showMaximized(frame.maximized);
      const { classList } = document.documentElement;
      classList.toggle('fixed-size', frame.maximized || !frame.resizable);
      // Two different things: the system may draw a border around square corners.
      classList.toggle('page-border', frame.pageBorder);
      classList.toggle('page-corners', frame.pageCorners);
      // The header is somewhere else then.
      if (float(frame.transparentCard && !frame.maximized)) again = true;
    } catch (error) {
      // The window is about to close.
      console.error(error);
    }
  }
  running = false;
}

// Also reports the first layout.
new ResizeObserver(sync).observe(header);
window.addEventListener('resize', sync);
// Sent by Companion when the window was maximized or restored, by whomever.
window.addEventListener('chrome:changed', sync);
for (const query of [dark, contrast]) query.addEventListener('change', sync);

header.addEventListener('mousedown', (event) => {
  if (event.target.closest(CONTROLS)) return;
  // Like in a title bar, the focus stays where it is.
  event.preventDefault();
  if (event.button !== 0 || nativeDrag) return;
  const { clientX: x, clientY: y } = event;
  // The system may refuse both, for example because the button is up again.
  if (event.detail === 2) invoke('toggle_window_maximize').then(sync, () => {});
  else invoke('start_window_drag', { press: { x, y } }).catch(() => {});
});

header.addEventListener('contextmenu', (event) => event.preventDefault());

function resizes(strip, direction) {
  strip.addEventListener('mousedown', (event) => {
    event.preventDefault();
    if (event.button === 0 && !nativeDrag) invoke('start_window_resize', { direction }).catch(() => {});
  });
}

resizes(edge, 'North');

if (document.documentElement.classList.contains('transparent-window')) {
  for (const parent of [document.body, ...document.querySelectorAll('dialog')]) {
    for (const direction of ['North', 'South', 'East', 'West', 'NorthEast', 'NorthWest', 'SouthEast', 'SouthWest']) {
      const strip = document.createElement('div');
      strip.className = 'card-edge';
      strip.dataset.direction = direction;
      resizes(strip, direction);
      parent.append(strip);
    }
  }
  // Maximized, the window is as large as the work area. Until Companion has told for sure, this
  // keeps the card from being drawn in its old shape for a moment.
  window.addEventListener('resize', () => {
    const { availWidth, availHeight } = window.screen;
    float(Math.abs(window.innerWidth - availWidth) > 1 || Math.abs(window.innerHeight - availHeight) > 1);
  });
  // The space around the card does nothing, and the focus stays where it is.
  for (const type of ['mousedown', 'contextmenu']) {
    document.addEventListener(type, (event) => {
      if (event.target === document.documentElement || event.target === document.body) event.preventDefault();
    });
  }
}

minimizeButton?.addEventListener('click', () => {
  invoke('minimize_window').catch(console.error);
});
maximizeButton?.addEventListener('click', () => {
  invoke('toggle_window_maximize').then(sync, console.error);
});
header.querySelector('.app-dialog-close').addEventListener('click', () => {
  invoke('close_window').catch(console.error);
});
