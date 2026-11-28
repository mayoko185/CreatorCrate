import { isEnhancementBound, markEnhancementBound } from './dom.js';
import {
  markdownBodyUnchanged,
  normalizeMarkdownLineEndings,
  readAuthoritativeMarkdown,
  textareaRenderOf,
} from './notes-markdown-source.js';

const NOTE_EDITOR_FORM_SELECTOR = '[data-notes-editor-form]';
const NOTE_EDITOR_HOST_SELECTOR = '[data-notes-editor-host]';
const NOTE_EDITOR_SOURCE_SELECTOR = '[data-notes-editor-source]';
const NOTE_EDITOR_NEW_CONTENT_ATTRIBUTE = 'data-notes-editor-new-content';
const NOTES_CODE_BLOCK_SELECTOR = '.notes-content pre > code';
const NOTES_CODE_COPY_BUTTON_SELECTOR = '.notes-code-copy';
const NOTES_CODE_COPY_FEEDBACK_MS = 1200;

// WP04B: CodeMirror is the one enhanced Notes editor. The legacy Toast UI
// editor, its loader, factory, stylesheets and registry entry are gone; a
// form the editor cannot be loaded for keeps its native Markdown textarea.
const NOTE_EDITOR_ENGINE = 'codemirror';

let codeMirrorEditorLoad;
const pendingNotesEditorForms = new WeakSet();

// A CodeMirror 6 Markdown source editor with a CreatorCrate toolbar
// (notes-editor-codemirror.js), loaded on demand as its own chunk.
function loadCodeMirrorEditor() {
  if (!codeMirrorEditorLoad) {
    codeMirrorEditorLoad = import('./notes-editor-codemirror.js').then((editorModule) => {
      const createEditor = editorModule.default;
      if (typeof createEditor !== 'function') {
        throw new TypeError('The CodeMirror Notes editor module did not expose its default factory.');
      }
      return createEditor;
    });
  }
  return codeMirrorEditorLoad;
}

// WP02-F1 (F2): the editor starts from the textarea exactly as it holds it now.
// That textarea was given the whole editable source before it could be edited
// (sourceTextareaFromBaseline), so whatever it holds by the time the editor
// arrives, untouched or typed into while it loaded, is the draft to keep.
// Whether the form is still the one to build on is settled for both engines
// before the factory runs (initializationCurrent).
//
// The editor preserves the source (WP02): its Markdown has LF line endings, so
// an unchanged body is told by comparing with the authoritative source's LF
// form, and is never sent in its place (prepareSubmission).

// WP02-F1 (F2): the editable source, shown before any editor loads. A textarea
// rendered from the authoritative source has lost its line endings and, by the
// HTML parser's rule, one leading newline; it is given the whole source in its
// LF form, once, as the form is enhanced and before anyone can type into it.
// One holding anything else (a draft rendered back) is left as it is. Never
// read again: from here on the textarea, or the editor built from it, is the
// draft.
function sourceTextareaFromBaseline(form, textarea) {
  const authoritative = readAuthoritativeMarkdown(form);
  if (authoritative !== null && textarea.value === textareaRenderOf(authoritative)) {
    textarea.value = normalizeMarkdownLineEndings(authoritative);
  }
}

// WP02-F1 (F4): what one request sends for its body, settled in that request's
// own entry list and nowhere else: the host hands it the FormData it is about
// to send. An unchanged body is left out, so the server keeps the authoritative
// source exactly as persisted (POST /notes/:id treats an absent `content` as
// unchanged); a changed one is the editor's Markdown as it is, never a
// textarea's normalized copy of it. Any other FormData of the form is left as
// its controls make it. Answers what was sent: whether `content` was included,
// and if so its exact value.
//
// WP04A-2: a form that creates a Page (`data-notes-editor-new-content`) has no
// stored body to keep, so its body is never left out: it is sent exactly as
// the editor holds it, an empty one included.
function prepareSourceSubmission(form, textarea, entries) {
  const name = textarea.name;
  // A disabled or unnamed source sends nothing already.
  if (!name || typeof entries?.has !== 'function' || !entries.has(name)) return { contentIncluded: false };
  const notesEditor = form.__creatorCrateNotesEditor;
  if (!notesEditor.createsContent && notesEditor.bodyUnchanged()) {
    entries.delete(name);
    return { contentIncluded: false };
  }
  const content = notesEditor.getMarkdown();
  entries.set(name, content);
  return { contentIncluded: true, content };
}

// WP04A-1-F2 (A): an engine resolves for every form that waited on it, some
// of which may be obsolete by then. Project Detail removes a closed or
// replaced dialog at once but releases its editor a second later
// (project-related-note-editor.js), so a load resolving in between finds the
// form off the page. The editor's factory runs only for a form still on the
// page, whose editor host is still on the page and still that form's own,
// and whose editor controller is still the one this initialization was
// prepared with (not released, not replaced by a later enhancement). A form
// that is merely hidden (a closed persistent dialog) is still on the page and
// initializes as ever. Nothing else waiting on the same load is affected.
function initializationCurrent({ form, host, owner }) {
  if (form.isConnected === false || host.isConnected === false) return false;
  if (typeof form.contains === 'function' && !form.contains(host)) return false;
  if (form.querySelector?.(NOTE_EDITOR_HOST_SELECTOR) !== host) return false;
  if (form.__creatorCrateNotesEditor !== owner || owner.destroyed()) return false;
  return !isEnhancementBound(form, 'notesEditorBound');
}

function initializeNotesEditor(target, createEditor) {
  const { form, textarea } = target;
  if (!initializationCurrent(target)) return;
  let editor = null;
  try {
    editor = createEditor(target);
    if (!editor) return;
    // A form unmounted while the editor loaded keeps its textarea.
    if (form.__creatorCrateNotesEditor.attach(editor) === false) return;
  } catch {
    editor?.destroy?.();
    return;
  }

  form.addEventListener('submit', () => {
    textarea.value = form.__creatorCrateNotesEditor.getMarkdown();
  });
  textarea.hidden = true;
  textarea.setAttribute?.('hidden', '');
  markEnhancementBound(form, 'notesEditorBound');
}

// WP04A-1..WP04A-4: every Notes form declares the editor it is written with
// (`data-notes-editor-engine="codemirror"`, notes/form.njk). WP04B: CodeMirror
// is the only engine, so every Notes form, declared or not, is mounted with
// it, and the editor is loaded once for all of them. There is no other
// enhanced editor to fall back to.
export function enhanceNotesEditor(scope = globalThis.document, { loadEditor } = {}) {
  if (!scope || typeof scope.querySelectorAll !== 'function') return 0;

  const forms = scope.querySelectorAll(NOTE_EDITOR_FORM_SELECTOR);
  const targets = [];
  forms.forEach((form) => {
    if (isEnhancementBound(form, 'notesEditorBound') || pendingNotesEditorForms.has(form)) return;

    const host = form.querySelector?.(NOTE_EDITOR_HOST_SELECTOR);
    const textarea = form.querySelector?.(NOTE_EDITOR_SOURCE_SELECTOR);
    if (!host || !textarea || typeof form.addEventListener !== 'function') return;

    let editor = null;
    let destroyed = false;
    const getMarkdown = () => (editor ? editor.getMarkdown() : textarea.value);
    // WP02-F2 (B): the exact body of a request that sent it and whose outcome is
    // unknown (chapter-dialogs.js showUnconfirmed). While the editor still holds
    // exactly that body, the body is compared with the authoritative source
    // exactly, not in its LF form, so a read holding only an equivalent source
    // (CRLF for LF) neither confirms the write nor makes it look clean, and a
    // retry sends it. It ends when it is fulfilled (an authoritative source or a
    // confirmed save holding it exactly), when the body is first seen to differ
    // (a newer draft supersedes it, and the older body is never replayed), on a
    // reset of the body (Discard, a refresh) and with the editor itself.
    let outstandingWrite = null;
    const outstanding = () => {
      if (outstandingWrite !== null && getMarkdown() !== outstandingWrite) outstandingWrite = null;
      return outstandingWrite;
    };
    // WP02-F3 (A): the exact bodies of included-body requests whose outcome is
    // still unknown (chapter-dialogs.js showUnconfirmed), any of which the server
    // may now hold instead of the authoritative source the form last read. Until
    // the source the server holds is known again (settleUnresolvedWrites), a body
    // is unchanged only when it is exactly each of them and exactly that source;
    // any other body, an Undo back to the older source included, is a newer
    // draft the server may not hold, so it stays dirty and a retry sends it.
    // Unlike the outstanding exact write, it does not end when the body differs:
    // that is when it matters. It also ends on a reset of the body (Discard, a
    // refresh) and with the editor itself.
    const unresolvedWrites = new Set();
    const bodyUnresolved = () => {
      if (unresolvedWrites.size === 0) return false;
      const body = getMarkdown();
      return Array.from(unresolvedWrites).some((content) => content !== body);
    };
    const exactBodyRequired = () => outstanding() !== null || unresolvedWrites.size > 0;
    // Whether the body is the given authoritative source unchanged.
    const bodyMatches = (authoritative) => {
      if (typeof authoritative !== 'string') return false;
      if (bodyUnresolved()) return false;
      const body = getMarkdown();
      return exactBodyRequired() ? body === authoritative : markdownBodyUnchanged(body, authoritative);
    };
    form.__creatorCrateNotesEditor = {
      // WP02: getMarkdown() is compared with the authoritative source's LF form
      // (note-dialog-dirty.js) and an unchanged body is left unsent. WP04B:
      // always so, CodeMirror being the only engine.
      preservesSource: true,
      // WP04A-2: whether the form creates a Page, whose body is always sent.
      createsContent: form.hasAttribute?.(NOTE_EDITOR_NEW_CONTENT_ATTRIBUTE) === true,
      // WP04A-1-F2 (A): whether the host has released this editor.
      destroyed: () => destroyed,
      attach(nextEditor) {
        if (destroyed) {
          nextEditor.destroy?.();
          return false;
        }
        editor = nextEditor;
        return true;
      },
      // For a host that removes the form (a dialog mounted per Page): the
      // editor's document listeners go with it, and a pending load attaches none.
      destroy() {
        destroyed = true;
        outstandingWrite = null;
        unresolvedWrites.clear();
        const current = editor;
        editor = null;
        current?.destroy?.();
      },
      getMarkdown,
      // The body is the authoritative source unchanged, read against the saved
      // baseline the form holds now. False where there is none to read, and,
      // while an exact write is outstanding, unless the source is exactly it.
      bodyUnchanged() {
        return bodyMatches(readAuthoritativeMarkdown(form));
      },
      bodyMatches,
      // WP02-F2 (B): the outstanding exact write, or null.
      outstandingExactWrite: outstanding,
      // WP02-F3 (A): whether the body differs from a write whose outcome is
      // unknown (a draft whatever the saved source holds), and whether the body
      // is compared with the saved source exactly rather than in its LF form.
      bodyUnresolved,
      exactBodyRequired,
      holdUnresolvedWrite(content) {
        if (typeof content === 'string') unresolvedWrites.add(content);
      },
      // The source the server holds is known again: a read installed it, or a
      // save was confirmed. Whatever those writes did is in that source.
      settleUnresolvedWrites() {
        unresolvedWrites.clear();
      },
      holdExactWrite(content) {
        if (typeof content === 'string' && getMarkdown() === content) outstandingWrite = content;
      },
      // Ends the outstanding write only when what is now known to be saved is
      // exactly it; anything else (an older or another body) leaves it standing.
      fulfilExactWrite(content) {
        if (outstandingWrite !== null && content === outstandingWrite) outstandingWrite = null;
      },
      resetMarkdown(markdown) {
        const value = String(markdown ?? '');
        outstandingWrite = null;
        unresolvedWrites.clear();
        textarea.value = value;
        editor?.setMarkdown(value, false);
      },
      // WP02-F1 (F4): shapes the entry list of the one request the host is
      // about to send, and answers what it sent for the body.
      prepareSubmission(entries) {
        return prepareSourceSubmission(form, textarea, entries);
      },
      // WP02-F3 (B): where the host's own request cannot be made (no fetch), a
      // source-preserving form is not submitted natively: the browser's own
      // submission can neither leave an unchanged body out nor send a changed
      // one exactly, and no entry list of its own can be told apart from any
      // other FormData built meanwhile. The host refuses that submission, sends
      // nothing and keeps the draft (app-dialogs.js refusesNativeSubmit); no
      // FormData of the form is touched. Without script the form is never
      // enhanced and its native textarea submits natively (routes/notes.js).
      refusesNativeSubmission: true,
    };

    sourceTextareaFromBaseline(form, textarea);
    pendingNotesEditorForms.add(form);
    targets.push({ form, host, textarea, owner: form.__creatorCrateNotesEditor });
  });

  if (targets.length === 0) return forms.length;
  const load = loadEditor || loadCodeMirrorEditor;
  let editorLoad;
  try {
    // A host's own loader is told which engine it is asked for.
    editorLoad = Promise.resolve(load(NOTE_EDITOR_ENGINE));
  } catch (error) {
    editorLoad = Promise.reject(error);
  }

  // A failed load leaves every waiting form with its Markdown textarea; no
  // other enhanced editor is tried.
  editorLoad.then((createEditor) => {
    if (typeof createEditor !== 'function') {
      throw new TypeError('The Notes editor loader did not return an editor factory.');
    }
    targets.forEach((target) => {
      pendingNotesEditorForms.delete(target.form);
      initializeNotesEditor(target, createEditor);
    });
  }).catch((error) => {
    targets.forEach((target) => pendingNotesEditorForms.delete(target.form));
    globalThis.console?.warn?.(
      '[CreatorCrate] Notes editor enhancement failed; the Markdown textarea remains available.',
      error,
    );
  });

  return forms.length;
}

function notesCodeCopyFeedback(button, label, ariaLabel) {
  button.textContent = label;
  button.setAttribute?.('aria-label', ariaLabel);
}

function bindNotesCodeCopyButton(button, code) {
  if (!button || isEnhancementBound(button, 'notesCodeCopyBound')) return;

  button.type = 'button';
  button.className = 'button button-small notes-code-copy';
  notesCodeCopyFeedback(button, 'Copy', 'Copy code');
  button.setAttribute?.('title', 'Copy code');

  const clipboard = globalThis.navigator?.clipboard;
  if (typeof clipboard?.writeText !== 'function') {
    button.disabled = true;
    button.setAttribute?.('aria-disabled', 'true');
    button.setAttribute?.('title', 'Copying is unavailable in this browser.');
    markEnhancementBound(button, 'notesCodeCopyBound');
    return;
  }

  let copying = false;
  let feedbackTimer = null;
  const restoreCopyLabel = () => {
    feedbackTimer = null;
    notesCodeCopyFeedback(button, 'Copy', 'Copy code');
  };

  button.addEventListener('click', async () => {
    if (copying) return;
    copying = true;
    button.disabled = true;
    if (feedbackTimer !== null) globalThis.clearTimeout?.(feedbackTimer);

    try {
      await clipboard.writeText(code.textContent);
      notesCodeCopyFeedback(button, 'Copied', 'Code copied');
    } catch {
      notesCodeCopyFeedback(button, 'Copy failed', 'Copy code failed');
    } finally {
      copying = false;
      button.disabled = false;
      feedbackTimer = globalThis.setTimeout?.(restoreCopyLabel, NOTES_CODE_COPY_FEEDBACK_MS) ?? null;
    }
  });

  markEnhancementBound(button, 'notesCodeCopyBound');
}

export function enhanceNotesCodeBlocks(scope = globalThis.document) {
  if (!scope || typeof scope.querySelectorAll !== 'function') return 0;

  const blocks = scope.querySelectorAll(NOTES_CODE_BLOCK_SELECTOR);
  blocks.forEach((code) => {
    const pre = code?.parentElement || code?.parentNode;
    const document = code?.ownerDocument || globalThis.document;
    if (!pre || !document || typeof document.createElement !== 'function') return;

    let button = pre.querySelector?.(NOTES_CODE_COPY_BUTTON_SELECTOR);
    if (!button) {
      button = document.createElement('button');
      pre.insertBefore?.(button, pre.firstChild || null);
    }
    pre.classList?.add('notes-code-block-enhanced');
    bindNotesCodeCopyButton(button, code);
  });

  return blocks.length;
}
