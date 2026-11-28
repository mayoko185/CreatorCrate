// The Markdown source editor for Project Detail's Edit Note (Notes Editor WP01
// pilot), loaded on demand by notes-editor.js. One CodeMirror 6 editor shows
// and edits the Markdown source itself: there is no preview, no WYSIWYG mode
// and no rendered Markdown. A CreatorCrate toolbar in the form's own DOM edits
// that source through CodeMirror transactions, so every command is one Undo.
//
// CodeMirror lives in a shadow root of the Notes host. There its styles are
// adopted as constructed stylesheets; in the page itself CodeMirror would add
// <style> elements, which the production CSP (style-src 'self') refuses.
import { EditorSelection, EditorState, Prec, RangeSetBuilder, StateEffect, StateField } from '@codemirror/state';
import {
  Decoration,
  EditorView,
  ViewPlugin,
  drawSelection,
  dropCursor,
  getDialog,
  highlightActiveLine,
  highlightSpecialChars,
  keymap,
} from '@codemirror/view';
import {
  defaultKeymap,
  history,
  historyKeymap,
  isolateHistory,
  redo,
  redoDepth,
  undo,
  undoDepth,
} from '@codemirror/commands';
import {
  HighlightStyle,
  LanguageDescription,
  LanguageSupport,
  StreamLanguage,
  bracketMatching,
  ensureSyntaxTree,
  indentUnit,
  syntaxHighlighting,
  syntaxTree,
  syntaxTreeAvailable,
} from '@codemirror/language';
import { markdown, markdownLanguage } from '@codemirror/lang-markdown';
// Already part of lang-markdown (for HTML in Markdown), so they cost nothing more.
import { css } from '@codemirror/lang-css';
import { html } from '@codemirror/lang-html';
import { javascript } from '@codemirror/lang-javascript';
import {
  closeSearchPanel,
  gotoLine,
  highlightSelectionMatches,
  openSearchPanel,
  search,
  searchKeymap,
  searchPanelOpen,
} from '@codemirror/search';
import { tags } from '@lezer/highlight';
import { initializeCreatorCrateDropdown, updateAssetViewerFilterDisclosureState } from './dropdowns.js';

const SVG_NS = 'http://www.w3.org/2000/svg';
const IS_MAC = /Mac|iPhone|iPad/.test(globalThis.navigator?.platform || '');
const MOD_LABEL = IS_MAC ? '⌘' : 'Ctrl+';
const MOD_ARIA = IS_MAC ? 'Meta' : 'Control';

// Fixed path data only (24×24, stroked like CreatorCrate's own icons).
const ICONS = {
  heading: 'M6 4v16M18 4v16M6 12h12',
  bold: 'M7 5h6a3.5 3.5 0 0 1 0 7H7zM7 12h7a3.5 3.5 0 0 1 0 7H7z',
  italic: 'M19 4h-9M14 20H5M15 4 9 20',
  strike: 'M16 5H9.5a3.5 3.5 0 0 0-2.4 6M4 12h16M14 12a3.5 3.5 0 0 1-.5 7H7',
  quote: 'M17 6H3M21 12H8M21 18H8M3 12v6',
  bullet: 'M9 6h11M9 12h11M9 18h11M4 6h.01M4 12h.01M4 18h.01',
  ordered: 'M10 6h10M10 12h10M10 18h10M4 4h1v4M4 8h2M4 14.5a1.2 1.2 0 0 1 2 .9c0 .8-2 1.6-2 2.6h2.2',
  task: 'm3 17 2 2 4-4M3 7l2 2 4-4M13 6h8M13 12h8M13 18h8',
  link: 'M10 13a5 5 0 0 0 7.54.54l3-3a5 5 0 0 0-7.07-7.07l-1.72 1.71M14 11a5 5 0 0 0-7.54-.54l-3 3a5 5 0 0 0 7.07 7.07l1.71-1.71',
  code: 'm16 18 6-6-6-6M8 6l-6 6 6 6',
  codeBlock: 'M5 3h14a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2zm5 6-3 3 3 3m4-6 3 3-3 3',
  table: 'M5 3h14a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2zM3 9h18M3 15h18M12 3v18',
  rule: 'M3 12h18M8 8l4-4 4 4M16 16l-4 4-4-4',
  tableEdit: 'M5 3h14a2 2 0 0 1 2 2v7H3V5a2 2 0 0 1 2-2zM3 7.5h18M12 3v9M12 15v6M9 18h6',
  undo: 'M9 14 4 9l5-5M4 9h10.5a5.5 5.5 0 0 1 0 11H11',
  redo: 'm15 14 5-5-5-5M20 9H9.5a5.5 5.5 0 0 0 0 11H13',
  search: 'M11 4a7 7 0 1 0 0 14 7 7 0 1 0 0-14zM21 21l-4.3-4.3',
  outline: 'M4 6h16M8 12h12M12 18h8M4 12h.01M8 18h.01',
  gotoLine: 'M4 5h16M4 19h16M4 12h9m-3-3 3 3-3 3M17 12h3',
  chevron: 'm6 9 6 6 6-6',
  help: 'M12 3a9 9 0 1 0 0 18 9 9 0 1 0 0-18zM9.1 9a3 3 0 0 1 5.8 1c0 2-2.9 2.5-2.9 4M12 17.5h.01',
};

function icon(document, name, className = 'notes-cm-icon') {
  const svg = document.createElementNS(SVG_NS, 'svg');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('fill', 'none');
  svg.setAttribute('stroke', 'currentColor');
  svg.setAttribute('stroke-width', '2');
  svg.setAttribute('stroke-linecap', 'round');
  svg.setAttribute('stroke-linejoin', 'round');
  svg.setAttribute('aria-hidden', 'true');
  svg.setAttribute('focusable', 'false');
  svg.setAttribute('class', className);
  const path = document.createElementNS(SVG_NS, 'path');
  path.setAttribute('d', ICONS[name]);
  svg.append(path);
  return svg;
}

// ── Fenced-code languages: a small set; the legacy modes load when first used ──

function legacyLanguage(load) {
  return () => load().then((mode) => new LanguageSupport(StreamLanguage.define(mode)));
}

export const CODE_LANGUAGES = [
  { id: 'js', name: 'JavaScript', alias: ['javascript', 'mjs', 'cjs', 'jsx'], load: async () => javascript({ jsx: true }) },
  { id: 'ts', name: 'TypeScript', alias: ['typescript', 'tsx'], load: async () => javascript({ typescript: true, jsx: true }) },
  { id: 'json', name: 'JSON', alias: [], load: legacyLanguage(() => import('@codemirror/legacy-modes/mode/javascript').then((m) => m.json)) },
  { id: 'html', name: 'HTML', alias: ['htm', 'xml', 'svg'], load: async () => html() },
  { id: 'css', name: 'CSS', alias: [], load: async () => css() },
  { id: 'python', name: 'Python', alias: ['py'], load: legacyLanguage(() => import('@codemirror/legacy-modes/mode/python').then((m) => m.python)) },
  { id: 'bash', name: 'Shell', alias: ['sh', 'shell', 'zsh', 'console'], load: legacyLanguage(() => import('@codemirror/legacy-modes/mode/shell').then((m) => m.shell)) },
  { id: 'yaml', name: 'YAML', alias: ['yml'], load: legacyLanguage(() => import('@codemirror/legacy-modes/mode/yaml').then((m) => m.yaml)) },
];

const codeLanguages = CODE_LANGUAGES.map(({ id, name, alias, load }) => LanguageDescription.of({
  name, alias: [id, ...alias], load,
}));

// The language a fenced block's info string highlights as, or null. This one
// function is the Markdown parser's `codeLanguages` (which hands it the info
// string's first word) and the help strip's reading of it, so the two always
// agree: an exact name or alias first, then CodeMirror's own fuzzy match
// (`python3` is Python), as @codemirror/lang-markdown matches a language list.
export function highlightedCodeLanguage(info) {
  const word = /\S*/.exec(String(info ?? ''))[0];
  return word ? LanguageDescription.matchLanguageName(codeLanguages, word, true) : null;
}

// ── Appearance (adopted into the shadow root by CodeMirror itself) ──

const notesHighlightStyle = HighlightStyle.define([
  { tag: tags.heading1, fontSize: '1.3em', fontWeight: '700' },
  { tag: tags.heading2, fontSize: '1.18em', fontWeight: '700' },
  { tag: tags.heading3, fontSize: '1.08em', fontWeight: '700' },
  { tag: [tags.heading4, tags.heading5, tags.heading6], fontWeight: '700' },
  { tag: tags.strong, fontWeight: '700' },
  { tag: tags.emphasis, fontStyle: 'italic' },
  { tag: tags.strikethrough, textDecoration: 'line-through' },
  { tag: tags.link, color: 'var(--link, #22d3ee)' },
  { tag: tags.url, color: '#a5b4fc' },
  { tag: tags.monospace, fontFamily: 'var(--mono, monospace)', color: '#7dd3fc' },
  { tag: tags.quote, color: 'var(--muted, #8b93a3)', fontStyle: 'italic' },
  { tag: [tags.processingInstruction, tags.contentSeparator], color: 'var(--muted, #8b93a3)' },
  { tag: tags.labelName, color: '#c4b5fd' },
  // Code inside fenced blocks.
  { tag: [tags.keyword, tags.modifier, tags.controlKeyword], color: '#c4b5fd' },
  { tag: [tags.string, tags.special(tags.string), tags.regexp], color: '#86efac' },
  { tag: [tags.number, tags.bool, tags.null, tags.atom], color: '#f9a8d4' },
  { tag: [tags.comment, tags.lineComment, tags.blockComment], color: 'var(--muted, #8b93a3)', fontStyle: 'italic' },
  { tag: [tags.function(tags.variableName), tags.function(tags.propertyName)], color: '#67e8f9' },
  { tag: [tags.typeName, tags.className, tags.tagName, tags.namespace], color: '#93c5fd' },
  { tag: [tags.propertyName, tags.attributeName], color: '#a5b4fc' },
  { tag: [tags.operator, tags.punctuation, tags.bracket], color: '#cbd5e1' },
  { tag: tags.invalid, color: 'var(--danger, #fb7185)' },
]);

const notesTheme = EditorView.theme({
  '&': {
    height: '100%',
    color: 'var(--text, #e8ecf1)',
    backgroundColor: 'var(--bg, #0d0f13)',
    fontSize: '0.9375rem',
  },
  '&.cm-focused': { outline: 'none' },
  '.cm-scroller': {
    fontFamily: 'inherit',
    lineHeight: '1.65',
    overflow: 'auto',
    scrollbarWidth: 'thin',
    scrollbarColor: 'var(--border-strong, #3a4353) transparent',
  },
  '.cm-content': { padding: '0.75rem 0', caretColor: 'var(--accent, #22d3ee)' },
  '.cm-line': { padding: '0 1rem' },
  '.cm-cursor, .cm-dropCursor': { borderLeft: '2px solid var(--accent, #22d3ee)' },
  '&.cm-focused > .cm-scroller > .cm-selectionLayer .cm-selectionBackground, .cm-selectionBackground, .cm-content ::selection': {
    backgroundColor: 'rgba(88, 166, 255, 0.34)',
  },
  '.cm-activeLine': { backgroundColor: 'transparent' },
  '&.cm-focused .cm-activeLine': { backgroundColor: 'rgba(255, 255, 255, 0.035)' },
  // The raised code background is painted by a pseudo-element under
  // CodeMirror's layers (the selection layer is at z-index -2 in the scroller),
  // not on the line itself: a line's own background covers the drawn selection.
  '.cm-notes-codeblock': {
    fontFamily: 'var(--mono, monospace)',
    fontSize: '0.875rem',
    position: 'relative',
  },
  '.cm-notes-codeblock::before': {
    content: '""',
    position: 'absolute',
    inset: '0',
    zIndex: '-10',
    pointerEvents: 'none',
    backgroundColor: 'var(--surface, #171b22)',
  },
  '.cm-notes-codeblock.cm-activeLine': { backgroundColor: 'transparent' },
  '&.cm-focused .cm-notes-codeblock.cm-activeLine::before': { backgroundColor: 'var(--surface-card, #1d222b)' },
  '.cm-searchMatch': {
    backgroundColor: 'rgba(34, 211, 238, 0.2)',
    outline: '1px solid rgba(34, 211, 238, 0.6)',
    borderRadius: '2px',
  },
  '.cm-searchMatch.cm-searchMatch-selected': {
    backgroundColor: 'rgba(167, 139, 250, 0.5)',
    outline: '1px solid var(--accent-2, #a78bfa)',
  },
  '.cm-selectionMatch': { backgroundColor: 'rgba(255, 255, 255, 0.08)' },
  '&.cm-focused .cm-matchingBracket': { backgroundColor: 'rgba(34, 211, 238, 0.18)', outline: 'none' },
  '.cm-panels': { backgroundColor: 'var(--surface-card, #1d222b)', color: 'var(--text, #e8ecf1)' },
  '.cm-panels.cm-panels-top': { borderBottom: '1px solid var(--border, #262c37)' },
  '& .cm-panel.cm-search': {
    padding: '0.5rem 2.5rem 0.5rem 0.75rem',
    fontSize: '0.8125rem',
    lineHeight: '1.5',
  },
  '& .cm-panel.cm-search input, & .cm-panel.cm-search button, & .cm-panel.cm-search label': {
    margin: '0.125rem 0.25rem 0.125rem 0',
    verticalAlign: 'middle',
  },
  '& .cm-panel .cm-textfield': {
    minHeight: '2rem',
    padding: '0.25rem 0.5rem',
    color: 'var(--text, #e8ecf1)',
    backgroundColor: 'var(--bg, #0d0f13)',
    border: '1px solid var(--border-strong, #3a4353)',
    borderRadius: 'var(--radius-sm, 0.375rem)',
    fontSize: '0.8125rem',
  },
  '& .cm-panel .cm-button': {
    minHeight: '2rem',
    padding: '0.25rem 0.625rem',
    color: 'var(--text, #e8ecf1)',
    backgroundColor: 'var(--surface, #171b22)',
    backgroundImage: 'none',
    border: '1px solid var(--border-strong, #3a4353)',
    borderRadius: 'var(--radius-sm, 0.375rem)',
    fontSize: '0.8125rem',
    cursor: 'pointer',
  },
  '& .cm-panel .cm-button:hover': { backgroundColor: 'var(--surface-hover, #232a38)' },
  '& .cm-panel .cm-button:active': { backgroundColor: 'var(--border, #262c37)', backgroundImage: 'none' },
  '& .cm-panel.cm-search label': { color: 'var(--muted, #8b93a3)', whiteSpace: 'nowrap' },
  '& .cm-panel.cm-search input[type=checkbox]': { accentColor: 'var(--accent, #22d3ee)' },
  '& .cm-panel.cm-search [name=close]': {
    top: '0.5rem',
    right: '0.5rem',
    width: '2rem',
    height: '2rem',
    padding: '0',
    color: 'var(--muted, #8b93a3)',
    fontSize: '1.25rem',
    lineHeight: '1',
    borderRadius: 'var(--radius-sm, 0.375rem)',
    cursor: 'pointer',
  },
  '& .cm-panel.cm-search [name=close]:hover': {
    color: 'var(--text, #e8ecf1)',
    backgroundColor: 'var(--surface-hover, #232a38)',
  },
  // Go to Line (WP03B-1): CodeMirror's own panel, below the source, in the
  // search panel's style.
  '.cm-panels.cm-panels-bottom': { borderTop: '1px solid var(--border, #262c37)' },
  '& .cm-panel.cm-goto-line': {
    padding: '0.5rem 2.75rem 0.5rem 0.75rem',
    fontSize: '0.8125rem',
    lineHeight: '1.5',
  },
  '& .cm-panel.cm-goto-line form': { display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: '0.25rem 0.5rem' },
  '& .cm-panel.cm-goto-line label': { color: 'var(--muted, #8b93a3)', fontSize: 'inherit', whiteSpace: 'nowrap' },
  '& .cm-panel.cm-goto-line .cm-textfield': { width: '7rem', marginLeft: '0.375rem' },
  '& .cm-panel.cm-goto-line .cm-textfield[aria-invalid="true"]': { borderColor: 'var(--danger, #fb7185)' },
  '& .cm-panel.cm-goto-line .cm-dialog-close': {
    top: '0.5rem',
    right: '0.5rem',
    width: '2rem',
    height: '2rem',
    padding: '0',
    color: 'var(--muted, #8b93a3)',
    fontSize: '1.25rem',
    lineHeight: '1',
    borderRadius: 'var(--radius-sm, 0.375rem)',
    cursor: 'pointer',
  },
  '& .cm-panel.cm-goto-line .cm-dialog-close:hover': {
    color: 'var(--text, #e8ecf1)',
    backgroundColor: 'var(--surface-hover, #232a38)',
  },
  '& .cm-panel :focus-visible': {
    outline: '2px solid var(--focus-ring, #58a6ff)',
    outlineOffset: '1px',
  },
}, { dark: true });

// Fenced code reads as code: monospace lines on a raised background.
const codeBlockLine = Decoration.line({ class: 'cm-notes-codeblock' });
const CODE_BLOCK_CONTAINERS = new Set(['Document', 'Blockquote', 'BulletList', 'OrderedList', 'ListItem']);

function codeBlockDecorations(view) {
  const builder = new RangeSetBuilder();
  const { doc } = view.state;
  const { from, to } = view.viewport;
  let next = 0;
  syntaxTree(view.state).iterate({
    from,
    to,
    enter(node) {
      // Fenced blocks sit at the top level or inside quotes and lists.
      if (node.name !== 'FencedCode') return CODE_BLOCK_CONTAINERS.has(node.name) ? undefined : false;
      let line = doc.lineAt(Math.max(node.from, from, next));
      const end = Math.min(node.to, to);
      while (line.from <= end) {
        builder.add(line.from, line.from, codeBlockLine);
        next = line.to + 1;
        if (line.number === doc.lines) break;
        line = doc.line(line.number + 1);
      }
      return false;
    },
  });
  return builder.finish();
}

const codeBlockHighlighter = ViewPlugin.fromClass(class {
  constructor(view) {
    this.decorations = codeBlockDecorations(view);
  }

  update(update) {
    if (update.docChanged || update.viewportChanged
      || syntaxTree(update.startState) !== syntaxTree(update.state)) {
      this.decorations = codeBlockDecorations(update.view);
    }
  }
}, { decorations: (plugin) => plugin.decorations });

// Search's Replace and Replace All are each their own Undo step. CodeMirror's
// history would otherwise join typing that follows within its grouping delay
// (and next to the change) into the replacement, so one Undo took back both.
const isolateReplacements = EditorState.transactionExtender.of((tr) => (
  tr.docChanged && tr.isUserEvent('input.replace') ? { annotations: isolateHistory.of('full') } : null));

// ── Source commands: each is one transaction, so one Undo step ──

function dispatchFormat(view, spec) {
  // A command that changes no source dispatches nothing: no Undo step, and
  // typing before and after it stays one history event.
  if (spec.changes !== undefined && view.state.changes(spec.changes).empty) {
    view.focus();
    return true;
  }
  // Its own history event: never merged with typing just before or after it.
  view.dispatch({ ...spec, scrollIntoView: true, userEvent: 'input.format', annotations: isolateHistory.of('full') });
  view.focus();
  return true;
}

// A command that refuses changes nothing and dispatches nothing.
function refuseFormat(view) {
  view.focus();
  return true;
}

// Link's refusal: the same, and false, so the editor can say why (UX-WP02-C).
function refuseLink(view) {
  view.focus();
  return false;
}

function syntaxAncestor(state, pos, name) {
  const tree = ensureSyntaxTree(state, Math.min(state.doc.length, pos + 1), 100) || syntaxTree(state);
  for (const side of [-1, 1]) {
    for (let node = tree.resolveInner(pos, side); node; node = node.parent) {
      if (node.name === name) return node;
    }
  }
  return null;
}

const INLINE_PLACEHOLDERS = { '**': 'bold text', '*': 'italic text', '~~': 'strikethrough', '`': 'code' };
// The node Markdown's parse gives the text each mark formats.
const MARK_NODES = { '**': 'StrongEmphasis', '*': 'Emphasis', '~~': 'Strikethrough' };
const EMPHASIS_NODES = new Set(Object.values(MARK_NODES));

// A character after an odd number of backslashes is a literal (`\*`), never a
// delimiter.
function escapedAt(state, pos) {
  let count = 0;
  while (pos - count > 0 && state.sliceDoc(pos - count - 1, pos - count) === '\\') count += 1;
  return count % 2 === 1;
}

// The whole document's Markdown parse, or null when it is not ready in time
// (a command then changes nothing rather than guess).
function parsedTree(state) {
  return ensureSyntaxTree(state, state.doc.length, 200);
}

// A node's opening and closing marks, when it is delimited by them.
function nodeMarks(node) {
  const open = node.firstChild;
  const close = node.lastChild;
  if (!open || open === close || !/Mark$/.test(open.name) || !/Mark$/.test(close.name)) return null;
  return { open, close };
}

// The innermost node covering all of [from, to).
function nodeSpanning(tree, from, to) {
  for (let node = tree.resolveInner(from, 1); node; node = node.parent) {
    if (node.from <= from && node.to >= to) return node;
  }
  return null;
}

// The parsed emphasis node of `name` that the selection is, or whose marks
// enclose exactly the selected text, through other emphasis around the same
// text (`***x***`). Asterisks the parse reads as literal text are never marks.
function emphasisNodeAt(tree, from, to, name) {
  if (from >= to) return null;
  const spanning = nodeSpanning(tree, from, to);
  // The selection is the node itself, maybe inside other emphasis: `⟨***x***⟩`.
  let exact = spanning && spanning.from === from && spanning.to === to ? spanning : null;
  while (exact && EMPHASIS_NODES.has(exact.name)) {
    if (exact.name === name) return nodeMarks(exact) ? exact : null;
    const marks = nodeMarks(exact);
    const inner = marks?.open.nextSibling;
    exact = inner && inner.from === marks.open.to && inner.to === marks.close.from ? inner : null;
  }
  // The selection is the text inside the node's marks.
  let contentFrom = from;
  let contentTo = to;
  for (let node = spanning; node; node = node.parent) {
    const emphasis = EMPHASIS_NODES.has(node.name);
    // A link or code span that is the selected text: look around it.
    if (!emphasis && node.from === contentFrom && node.to === contentTo) continue;
    const marks = emphasis ? nodeMarks(node) : null;
    if (!marks || marks.open.to !== contentFrom || marks.close.from !== contentTo) return null;
    if (node.name === name) return node;
    contentFrom = node.from;
    contentTo = node.to;
  }
  return null;
}

const INLINE_BLOCKS = /^(?:Paragraph|ATXHeading\d|SetextHeading\d|TableHeader|TableRow)$/;

// The extent of the text blocks (paragraph, heading, table row) holding
// [from, to): Markdown pairs inline marks only within one of them.
function inlineBlockAround(state, tree, from, to) {
  let blockFrom = state.doc.lineAt(from).from;
  let blockTo = state.doc.lineAt(to).to;
  for (const [pos, side] of [[from, 1], [to, -1]]) {
    for (let node = tree.resolveInner(pos, side); node; node = node.parent) {
      if (!INLINE_BLOCKS.test(node.name)) continue;
      blockFrom = Math.min(blockFrom, node.from);
      blockTo = Math.max(blockTo, node.to);
      break;
    }
  }
  return { from: blockFrom, to: blockTo };
}

// How Markdown reads [from, to): the runs of text that are not marks, each with
// the names of the nodes around it (its formatting, its block) in a stable
// order. One walk of the parse, not a lookup per character.
function inlineReading(state, tree, from, to) {
  const runs = [];
  const names = [];
  let pos = from;
  const emit = (end) => {
    const runFrom = Math.max(pos, from);
    const runTo = Math.min(end, to);
    if (runFrom < runTo) {
      runs.push({ from: runFrom, to: runTo, text: state.sliceDoc(runFrom, runTo), names: [...names].sort().join(' ') });
    }
  };
  tree.iterate({
    from,
    to,
    enter(node) {
      emit(node.from);
      pos = Math.max(pos, node.from);
      // A mark's own characters are not text.
      if (/Mark$/.test(node.name)) {
        pos = Math.max(pos, node.to);
        return false;
      }
      names.push(node.name);
      return undefined;
    },
    leave(node) {
      emit(node.to);
      pos = Math.max(pos, node.to);
      names.pop();
    },
  });
  return runs;
}

// The part of a reading inside [from, to).
function readingWithin(reading, from, to) {
  const part = [];
  for (const run of reading) {
    const runFrom = Math.max(run.from, from);
    const runTo = Math.min(run.to, to);
    if (runFrom < runTo) {
      part.push({ ...run, from: runFrom, to: runTo, text: run.text.slice(runFrom - run.from, runTo - run.from) });
    }
  }
  return part;
}

// The part of a reading outside the sorted, disjoint ranges.
function readingOutside(reading, ranges) {
  const part = [];
  let start = -Infinity;
  for (const range of ranges) {
    part.push(...readingWithin(reading, start, range.from));
    start = range.to;
  }
  part.push(...readingWithin(reading, start, Infinity));
  return part;
}

// Neighbouring runs that read alike are one, so two readings compare equal
// exactly when every character reads alike, however the parse split them.
function joinedReading(reading) {
  const joined = [];
  for (const run of reading) {
    const last = joined[joined.length - 1];
    if (last && last.names === run.names) last.text += run.text;
    else joined.push({ text: run.text, names: run.names });
  }
  return joined;
}

function sameReading(a, b) {
  const left = joinedReading(a);
  const right = joinedReading(b);
  return left.length === right.length
    && left.every((run, index) => run.text === right[index].text && run.names === right[index].names);
}

const withName = (names, name) => (names ? `${names} ${name}` : name).split(' ').sort().join(' ');
function withoutName(names, name) {
  const list = names.split(' ');
  const index = list.indexOf(name);
  if (index >= 0) list.splice(index, 1);
  return list.join(' ');
}
const hasName = (names, name) => names.split(' ').includes(name);

// Checks a whole formatting command against Markdown's own parse before it is
// made: all its edits at once, so marks written for one selection can never
// pair with another's. The document is parsed once with every edit made, and
// each text block the edits touch is read once before and once after. Outside
// the edits those blocks must read exactly as they did (no neighbouring mark,
// code span or literal taken in, merged or lost); each edit's own
// `inside(before, after, tree, from, to)` judges its edited text.
function formatKeepsMeaning(state, edits, changes) {
  const tree = parsedTree(state);
  if (!tree) return false;
  const next = state.update({ changes }).state;
  const nextTree = parsedTree(next);
  if (!nextTree) return false;
  const blocks = [];
  for (const edit of edits) {
    const region = {
      edit,
      from: edit.from,
      to: edit.to,
      newFrom: changes.mapPos(edit.from, -1),
      newTo: changes.mapPos(edit.to, 1),
    };
    const block = inlineBlockAround(state, tree, edit.from, edit.to);
    const last = blocks[blocks.length - 1];
    if (last && block.from <= last.to) {
      last.to = Math.max(last.to, block.to);
      last.regions.push(region);
    } else {
      blocks.push({ ...block, regions: [region] });
    }
  }
  return blocks.every((block) => {
    const before = inlineReading(state, tree, block.from, block.to);
    const after = inlineReading(next, nextTree, changes.mapPos(block.from, -1), changes.mapPos(block.to, 1));
    const unchangedText = sameReading(
      readingOutside(before, block.regions),
      readingOutside(after, block.regions.map((region) => ({ from: region.newFrom, to: region.newTo }))),
    );
    return unchangedText && block.regions.every(({ edit, from, to, newFrom, newTo }) => edit.inside(
      readingWithin(before, from, to),
      readingWithin(after, newFrom, newTo),
      nextTree,
      newFrom,
      newTo,
    ));
  });
}

// The selections a command formats, in document order. A run of selections
// that each touch the next (`aa` and `aa` in `aaaa`, after Ctrl+D) is one
// group, formatted as one span: marks between them would join them instead.
function selectionGroups(state) {
  const groups = [];
  for (const range of state.selection.ranges) {
    const last = groups[groups.length - 1];
    if (last && !last.empty && !range.empty && last.to === range.from) {
      last.to = range.to;
      last.ranges.push(range);
    } else {
      groups.push({ from: range.from, to: range.to, empty: range.empty, ranges: [range] });
    }
  }
  return groups;
}

// A selection after the command: the same text, moved by its edits (a
// position at an inserted mark stays inside it, never takes it in).
function mappedRange(changes, from, to) {
  const start = changes.mapPos(from, 1);
  const end = changes.mapPos(to, -1);
  return end < start ? EditorSelection.cursor(start) : EditorSelection.range(start, end);
}

const clampedRange = (range, from, to) => ({ from: Math.max(range.from, from), to: Math.min(range.to, to) });

// A selection after the command, kept within [from, to) (the text that
// stays), moved by its edits and still pointing the way it did.
function keptRange(changes, range, from = range.from, to = range.to) {
  const kept = clampedRange(range, from, to);
  const mapped = mappedRange(changes, kept.from, kept.to);
  return range.anchor > range.head && !mapped.empty ? EditorSelection.range(mapped.to, mapped.from) : mapped;
}

// Formats every selection group in one transaction, or none: `editFor` gives a
// group's edit ({ from, to, changes, inside, select }) or null to refuse it.
// The edits together are checked against Markdown's parse before anything is
// dispatched; any refusal leaves the source and selection as they were.
function formatSelections(view, editFor) {
  const { state } = view;
  // Without the whole parse, existing formatting cannot be told from none: a
  // removal must never turn into another layer (UX-WP02-A-F4).
  const tree = parsedTree(state);
  if (!tree) return refuseFormat(view);
  const edits = [];
  for (const group of selectionGroups(state)) {
    // Text shown literally (an image's alt text, a code block) is never
    // formatted or unformatted, whatever the selection (UX-WP02-A-F1).
    if (inLiteralText(tree, group.from, group.to)) return refuseFormat(view);
    const edit = editFor(state, group, tree);
    if (!edit) return refuseFormat(view);
    edit.groups ??= [group];
    edits.push(edit);
  }
  // Selections whose removals share an existing span remove each span once
  // (UX-WP02-A, UX-WP02-A-F2): their edits become one over the union of their
  // spans, which still maps every selection by its own spans.
  const shared = sharedRemovals(edits);
  if (!shared) return refuseFormat(view);
  const planned = shared.sort((a, b) => a.from - b.from);
  edits.length = 0;
  edits.push(...planned);
  // Edits whose regions overlap are not combined. Regions that only meet are,
  // when their actual delimiter changes do not collide (UX-WP02-A-F2): two
  // touching spans removed together, never a mark inserted against another
  // edit's change.
  for (let index = 1; index < edits.length; index += 1) {
    if (edits[index].from < edits[index - 1].to) return refuseFormat(view);
  }
  if (!changesStayApart(edits.flatMap((edit) => [edit.changes].flat()))) return refuseFormat(view);
  const changes = state.changes(edits.flatMap((edit) => edit.changes));
  if (changes.empty) return refuseFormat(view);
  if (!formatKeepsMeaning(state, edits, changes)) return refuseFormat(view);
  const ranges = edits.flatMap((edit) => edit.select(changes));
  // Each edit selects its groups' ranges in order: the primary is found by
  // the original range it came from, wherever its edit was planned.
  const sources = edits.flatMap((edit) => edit.groups.flatMap((group) => group.ranges));
  if (sources.length !== ranges.length) return refuseFormat(view);
  const selection = EditorSelection.create(ranges, Math.max(0, sources.indexOf(state.selection.main)));
  // Every selection must stay its own: if two would land on one another
  // CodeMirror merges them, so the command is declined (UX-WP02-A-F3).
  if (selection.ranges.length !== state.selection.ranges.length) return refuseFormat(view);
  return dispatchFormat(view, { changes, selection });
}

// Change specs, in any order, that neither overlap nor put an insertion
// against another change's edge (where their order would be a guess).
function changesStayApart(specs) {
  const sorted = specs
    .map((spec) => ({ from: spec.from, to: spec.to ?? spec.from, insert: Boolean(spec.insert) }))
    .sort((a, b) => a.from - b.from || a.to - b.to);
  for (let index = 1; index < sorted.length; index += 1) {
    const [last, change] = [sorted[index - 1], sorted[index]];
    if (change.from < last.to) return false;
    if (change.from === last.to && (change.insert || last.insert)) return false;
  }
  return true;
}

// Whether [from, to) (a caret when empty) lies within text Markdown shows
// literally: strictly inside, so a whole image may still be formatted.
function inLiteralText(tree, from, to) {
  const start = from === to ? tree.resolveInner(from, 1) : nodeSpanning(tree, from, to);
  for (let node = start; node; node = node.parent) {
    if (!LITERAL_INLINE.has(node.name)) continue;
    if (from === to ? node.from < from && from < node.to : node.from <= from && to <= node.to
      && (node.from < from || to < node.to)) return true;
  }
  return false;
}

// A group's text without the whitespace at its edges, which stays outside marks.
function trimmedGroup(state, group) {
  const text = state.sliceDoc(group.from, group.to);
  const lead = /^\s*/.exec(text)[0].length;
  const trail = text.length === lead ? 0 : /\s*$/.exec(text)[0].length;
  return { from: group.from + lead, to: group.to - trail };
}

// ── Existing formatting (UX-WP02-A): what Markdown's parse already formats ──

// Inline formatting each toolbar toggle reads, by the node the parse gives it.
export const INLINE_FORMATS = { bold: 'StrongEmphasis', italic: 'Emphasis', strikethrough: 'Strikethrough', code: 'InlineCode' };
const INLINE_FORMAT_NAMES = new Set(Object.values(INLINE_FORMATS));
// Text in these is shown literally (an image's alt text, a code block): no
// formatting inside it is any, as the help strip reads it too.
const LITERAL_INLINE = new Set(['CodeBlock', 'FencedCode', 'HTMLBlock', 'CommentBlock', 'ProcessingInstructionBlock', 'Image']);

// The parsed `name` node holding [from, to): for a caret, one it is strictly
// inside (a caret just before or after a span is outside it); for a
// selection, the nearest one covering all of it, through any other formatting
// or a link between. Never one in literal text.
function formattingAncestor(tree, from, to, name) {
  let found = null;
  for (let node = from === to ? tree.resolveInner(from, 1) : nodeSpanning(tree, from, to); node; node = node.parent) {
    // Anywhere inside literal text (`![**alt**](x)`), nothing is formatting.
    if (LITERAL_INLINE.has(node.name)) return null;
    if (found || node.name !== name) continue;
    if (from === to ? node.from < from && from < node.to : node.from <= from && to <= node.to) found = node;
  }
  return found;
}

// The existing spans a group's command removes: the span the selection is, or
// whose content it is (exactly, or without the whitespace at its edges), as
// before; else the span holding the caret or the selection, wherever in it;
// else, when all the selected text already has this formatting (the toolbar
// reads it active), every such span the selection reaches, removed together
// (UX-WP02-A-F2). `exact(from, to)` finds the span the first way;
// `spanOf(node)` reads a parsed node as one, or null when it cannot come off.
// Null when there is none to remove; an entry null when one cannot.
function existingSpansFor(state, tree, group, name, { exact, spanOf }) {
  const trimmed = group.empty ? group : trimmedGroup(state, group);
  // A selection of only whitespace is looked up as it is.
  const reach = group.empty || trimmed.from < trimmed.to ? trimmed : group;
  for (const range of [group, reach]) {
    const found = range.from < range.to ? exact(range.from, range.to) : null;
    if (found) return [found];
  }
  const around = formattingAncestor(tree, reach.from, reach.to, name);
  if (around) return [spanOf(around)];
  if (group.empty || selectionFormats(state, tree, group.from, group.to)[FORMAT_OF[name]] !== 'active') return null;
  const spans = [];
  tree.iterate({
    from: group.from,
    to: group.to,
    enter(node) {
      if (LITERAL_INLINE.has(node.name)) return false;
      if (node.name !== name) return undefined;
      if (node.from < group.to && group.from < node.to) spans.push(spanOf(node.node));
      return false;
    },
  });
  return spans.length > 0 ? spans : null;
}

const FORMAT_OF = Object.fromEntries(Object.entries(INLINE_FORMATS).map(([format, name]) => [name, format]));

// One edit removes one span, however many selections are in it.
const spanKey = (node) => `${node.from}:${node.to}`;

// An emphasis node as a span to remove: its two marks go.
function emphasisSpan(node) {
  const marks = node ? nodeMarks(node) : null;
  if (!marks) return null;
  const { open, close } = marks;
  return {
    from: node.from,
    to: node.to,
    contentFrom: open.to,
    contentTo: close.from,
    cuts: [{ from: open.from, to: open.to }, { from: close.from, to: close.to }],
  };
}

// The edit removing the spans (in document order) from a group's text: each
// one's cuts go, and everything else in them reads as before, without this
// one formatting. Null if any span cannot come off.
function removalEdit(group, spans, name) {
  if (spans.some((span) => !span)) return null;
  return removalOf([{ group, spans }], name);
}

// Whether two removals of one parsed span cut exactly the same text.
function sameRemoval(a, b) {
  return a.contentFrom === b.contentFrom && a.contentTo === b.contentTo && a.cuts.length === b.cuts.length
    && a.cuts.every((cut, index) => cut.from === b.cuts[index].from && cut.to === b.cuts[index].to);
}

// One edit removing the spans several groups ask for (each part: a group and
// its spans, in document order): each individual span, by its parsed extent,
// is cut once, and each group's ranges are kept within its own spans. Null
// when groups ask to remove one span differently (one strips a code span's
// padding, another keeps it): no proposal wins over another (UX-WP02-A-F3).
function removalOf(parts, name) {
  const byKey = new Map();
  for (const part of parts) {
    for (const span of part.spans) {
      const key = spanKey(span);
      const known = byKey.get(key);
      if (known && !sameRemoval(known, span)) return null;
      if (!known) byKey.set(key, span);
    }
  }
  const spans = [...byKey.values()].sort((a, b) => a.from - b.from || b.to - a.to);
  const cuts = spans.flatMap((span) => span.cuts).sort((a, b) => a.from - b.from || a.to - b.to);
  return {
    name,
    parts,
    spanKeys: new Set(byKey.keys()),
    groups: parts.map((part) => part.group),
    from: spans[0].from,
    to: Math.max(...spans.map((span) => span.to)),
    changes: cuts,
    inside: (before, after) => sameReading(
      readingOutside(before, cuts).map((run) => ({ ...run, names: withoutName(run.names, name) })),
      after,
    ),
    select: (changes) => parts.flatMap(({ group, spans: own }) => group.ranges.map(
      (range) => keptRange(changes, range, own[0].contentFrom, own[own.length - 1].contentTo),
    )),
  };
}

// Removal edits that share any individual span become one (transitively: a
// span shared with either of two joins all three); other edits stay as they
// are. The combined edit's actual cuts are then checked like any other's.
// Null when the joined edits disagree on how to remove a shared span.
function sharedRemovals(edits) {
  const planned = [];
  for (const edit of edits) {
    if (!edit.spanKeys) {
      planned.push(edit);
      continue;
    }
    const sharing = planned.filter((other) => other.spanKeys
      && [...edit.spanKeys].some((key) => other.spanKeys.has(key)));
    if (sharing.length === 0) {
      planned.push(edit);
      continue;
    }
    const parts = [...sharing.flatMap((other) => other.parts), ...edit.parts];
    const joined = removalOf(parts, edit.name);
    if (!joined) return null;
    for (const other of sharing) planned.splice(planned.indexOf(other), 1);
    planned.push(joined);
  }
  return planned;
}

// Wraps each selection in a Markdown mark, or unwraps the span Markdown's parse
// shows that mark making around it: the span the selection is, holds the
// caret, or holds the selection, whole; or, when every selected word already
// has the mark, all the spans the selection reaches. Whitespace at the
// selection's edges stays outside new marks. The edits are checked together
// against the parse first: if any would remove literal characters, or change
// how anything around it reads, none is made.
export function toggleInlineMark(view, mark) {
  if (mark === '`') return toggleInlineCode(view);
  const name = MARK_NODES[mark];
  return formatSelections(view, (state, group, tree) => {
    const spans = existingSpansFor(state, tree, group, name, {
      exact: (from, to) => emphasisSpan(emphasisNodeAt(tree, from, to, name)),
      spanOf: emphasisSpan,
    });
    if (spans) return removalEdit(group, spans, name);
    const { from, to } = trimmedGroup(state, group);
    // A backslash just before either new mark would escape it into a literal.
    if (escapedAt(state, from) || (from < to && escapedAt(state, to))) return null;
    if (from >= to) {
      const placeholder = INLINE_PLACEHOLDERS[mark] || 'text';
      return {
        from: group.from,
        to: group.to,
        changes: { from: group.from, to: group.to, insert: `${mark}${placeholder}${mark}` },
        inside: (before, after) => after.map((run) => run.text).join('') === placeholder
          && after.every((run) => hasName(run.names, name)),
        select: (changes) => {
          const start = changes.mapPos(group.from, -1) + mark.length;
          return group.ranges.map(() => EditorSelection.range(start, start + placeholder.length));
        },
      };
    }
    return {
      from,
      to,
      changes: [{ from, insert: mark }, { from: to, insert: mark }],
      // The selected text reads as before, now inside the new mark too.
      inside: (before, after) => sameReading(before.map((run) => ({ ...run, names: withName(run.names, name) })), after),
      select: (changes) => group.ranges.map((range) => keptRange(changes, range, from, to)),
    };
  });
}

// A code span's delimiter is a backtick run longer than any inside it, and
// content that starts or ends with a backtick is padded with one space, which
// Markdown strips again (`` `a` ``).
function codeSpan(text) {
  const runs = Array.from(text.matchAll(/`+/g), (match) => match[0].length);
  const fence = '`'.repeat(runs.length > 0 ? Math.max(...runs) + 1 : 1);
  const pad = text.startsWith('`') || text.endsWith('`') ? ' ' : '';
  return { open: `${fence}${pad}`, close: `${pad}${fence}` };
}

// The code span (as Markdown parses it) that the selection is, or whose content
// it is: its delimiters and their one-space padding, if any, go; the content stays.
function codeSpanAt(tree, state, from, to) {
  for (const [pos, side] of [[from, -1], [from, 1], [to, -1]]) {
    for (let node = tree.resolveInner(pos, side); node; node = node.parent) {
      if (node.name !== 'InlineCode') continue;
      const open = node.firstChild;
      const close = node.lastChild;
      if (!open || open === close || open.name !== 'CodeMark' || close.name !== 'CodeMark') break;
      if (node.from === from && node.to === to) {
        return { from, to, contentFrom: open.to, contentTo: close.from };
      }
      for (const pad of [0, 1]) {
        if (open.to + pad === from && close.from - pad === to
          && (pad === 0 || (state.sliceDoc(open.to, from) === ' ' && state.sliceDoc(to, close.from) === ' '))) {
          return { from: node.from, to: node.to, contentFrom: from, contentTo: to };
        }
      }
      break;
    }
  }
  return null;
}

// Whether the parse after an edit has a code span exactly over [from, to),
// delimited by `fence`-long backtick runs: the new span, not one merged with a
// neighbouring backtick run.
function codeSpanExactly(tree, from, to, fence) {
  const node = nodeSpanning(tree, from, to);
  const marks = node && node.name === 'InlineCode' && node.from === from && node.to === to ? nodeMarks(node) : null;
  return Boolean(marks) && marks.open.to - marks.open.from === fence && marks.close.to - marks.close.from === fence;
}

// A parsed code span's extent and content, or null without its two code marks.
function codeSpanOf(node) {
  const marks = node ? nodeMarks(node) : null;
  if (!marks || marks.open.name !== 'CodeMark' || marks.close.name !== 'CodeMark') return null;
  return { from: node.from, to: node.to, contentFrom: marks.open.to, contentTo: marks.close.from };
}

// A code span as a span to remove: its delimiters, and padding added to hold
// a backtick at the content's edge, go; the content stays.
function codeRemoval(state, found) {
  if (!found) return null;
  let { contentFrom, contentTo } = found;
  const content = state.sliceDoc(contentFrom, contentTo);
  if (/^ [^]*[^ ][^]* $/.test(content) && /^ `|` $/.test(content)) {
    contentFrom += 1;
    contentTo -= 1;
  }
  return {
    from: found.from,
    to: found.to,
    contentFrom,
    contentTo,
    cuts: [{ from: found.from, to: contentFrom }, { from: contentTo, to: found.to }],
  };
}

// Inline code: wraps each selection in a code span that safely holds any
// backticks it contains, or removes the span the selection is, holds the
// caret, or holds the selection, whole. The freed content must read as the
// same plain text it showed as code (no emphasis, link, entity or escape made
// of its characters); else, or if any span would merge with neighbouring
// backticks (`a`⟨x⟩`b`) or with another selection's, or change how anything
// around it reads, none is made.
function toggleInlineCode(view) {
  return formatSelections(view, (state, group, tree) => {
    const spans = existingSpansFor(state, tree, group, 'InlineCode', {
      exact: (from, to) => codeRemoval(state, codeSpanAt(tree, state, from, to)),
      spanOf: (node) => codeRemoval(state, codeSpanOf(node)),
    });
    if (spans) return removalEdit(group, spans, 'InlineCode');
    const { from, to } = trimmedGroup(state, group);
    // A backslash just before the opening backtick would escape it.
    if (escapedAt(state, from)) return null;
    if (from >= to) {
      const placeholder = INLINE_PLACEHOLDERS['`'];
      return {
        from: group.from,
        to: group.to,
        changes: { from: group.from, to: group.to, insert: `\`${placeholder}\`` },
        inside: (before, after, tree, newFrom, newTo) => codeSpanExactly(tree, newFrom, newTo, 1),
        select: (changes) => {
          const start = changes.mapPos(group.from, -1) + 1;
          return group.ranges.map(() => EditorSelection.range(start, start + placeholder.length));
        },
      };
    }
    const { open, close } = codeSpan(state.sliceDoc(from, to));
    const fence = open.replace(/ $/, '').length;
    return {
      from,
      to,
      changes: [{ from, insert: open }, { from: to, insert: close }],
      inside: (before, after, tree, newFrom, newTo) => codeSpanExactly(tree, newFrom, newTo, fence),
      select: (changes) => group.ranges.map((range) => keptRange(changes, range, from, to)),
    };
  });
}

// The formatting each inline toggle shows (UX-WP02-A), from the parse the
// editor already keeps (never forced or redone here): 'active' when the caret
// is inside that formatting or all the selected text has it, 'inactive' when
// none does, 'mixed' when some does, or the selections disagree. A caret is
// read as the command reads it (strictly inside a span); a selection by one
// walk of its own part of the parse, never character by character. Text the
// parse has not reached yet reads as unformatted until it does.
const INACTIVE_FORMATS = () => Object.fromEntries(Object.keys(INLINE_FORMATS).map((format) => [format, 'inactive']));

function selectionFormats(state, tree, from, to) {
  // Per formatting name: [has it, lacks it], for text that is not only
  // whitespace (which formatting commands leave outside marks) and for any text.
  const seen = { text: new Map(), space: new Map() };
  for (const name of INLINE_FORMAT_NAMES) {
    seen.text.set(name, [false, false]);
    seen.space.set(name, [false, false]);
  }
  const depth = new Map([...INLINE_FORMAT_NAMES].map((name) => [name, 0]));
  let literal = 0;
  let pos = from;
  let anyText = false;
  const emit = (end) => {
    const runFrom = Math.max(pos, from);
    const runTo = Math.min(end, to);
    if (runFrom >= runTo) return;
    const which = /\S/.test(state.sliceDoc(runFrom, runTo)) ? seen.text : seen.space;
    if (which === seen.text) anyText = true;
    for (const [name, flags] of which) flags[literal === 0 && depth.get(name) > 0 ? 0 : 1] = true;
  };
  // Once text both with and without every formatting is seen, all are mixed
  // whatever follows: the rest of a large selection is not walked.
  const decided = () => anyText && [...seen.text.values()].every(([has, lacks]) => has && lacks);
  tree.iterate({
    from,
    to,
    enter(node) {
      if (decided()) return false;
      emit(node.from);
      pos = Math.max(pos, node.from);
      if (/Mark$/.test(node.name)) {
        pos = Math.max(pos, node.to);
        return false;
      }
      if (LITERAL_INLINE.has(node.name)) literal += 1;
      if (depth.has(node.name)) depth.set(node.name, depth.get(node.name) + 1);
      return undefined;
    },
    leave(node) {
      emit(node.to);
      pos = Math.max(pos, node.to);
      if (LITERAL_INLINE.has(node.name)) literal -= 1;
      if (depth.has(node.name)) depth.set(node.name, depth.get(node.name) - 1);
    },
  });
  const flags = anyText ? seen.text : seen.space;
  const formats = {};
  for (const [format, name] of Object.entries(INLINE_FORMATS)) {
    const [has, lacks] = flags.get(name);
    // Only marks selected: read as a caret inside the span they belong to.
    if (!has && !lacks) formats[format] = formattingAncestor(tree, from, to, name) ? 'active' : 'inactive';
    else formats[format] = has && lacks ? 'mixed' : has ? 'active' : 'inactive';
  }
  return formats;
}

export function inlineFormatStates(state) {
  const tree = syntaxTree(state);
  let result = null;
  for (const range of state.selection.ranges) {
    if (!syntaxTreeAvailable(state, Math.min(state.doc.length, range.to + 1))) return INACTIVE_FORMATS();
    const formats = range.empty
      ? Object.fromEntries(Object.entries(INLINE_FORMATS).map(([format, name]) => [
        format, formattingAncestor(tree, range.from, range.from, name) ? 'active' : 'inactive',
      ]))
      : selectionFormats(state, tree, range.from, range.to);
    if (!result) {
      result = formats;
      continue;
    }
    for (const format of Object.keys(result)) {
      if (result[format] !== formats[format]) result[format] = 'mixed';
    }
  }
  return result || INACTIVE_FORMATS();
}

// ── Existing block formatting (UX-WP02-B): what Markdown's parse makes of each line ──
//
// Headings, lists, tasks and quotations are read from the Markdown parse, never
// from a line's leading characters: `#5`, `\- x`, `* * *` and lines inside code
// are not headings or list items. Each line is read once: the containers it is
// in (quotes, list items), its block (a paragraph, a heading, a code block…),
// and its own marks at its start. A line can be in a container without carrying
// it: a paragraph's lazy continuation (`> a` then `b`) is in the quote but does
// not show it, and reads as an ordinary line of its own.

const LINE_CONTAINERS = new Set(['Blockquote', 'ListItem']);
const LINE_BLOCK = /^(?:Paragraph|Task|ATXHeading[1-6]|SetextHeading[12]|FencedCode|CodeBlock|HTMLBlock|CommentBlock|ProcessingInstructionBlock|HorizontalRule|Table|LinkReference)$/;
const LITERAL_LINE_BLOCKS = new Set(['FencedCode', 'CodeBlock', 'HTMLBlock', 'CommentBlock', 'ProcessingInstructionBlock']);
const LINE_PREFIX_MARKS = new Set(['QuoteMark', 'ListMark', 'TaskMarker']);
const ATX_HEADING = /^ATXHeading([1-6])$/;
const SETEXT_HEADING = /^SetextHeading([12])$/;
const isSpace = (char) => char === ' ' || char === '\t';

// A position's column in its line, with tabs to the next multiple of four.
function columnIn(text, index) {
  let column = 0;
  for (let at = 0; at < index; at += 1) column = text[at] === '\t' ? column + 4 - (column % 4) : column + 1;
  return column;
}

// The first position from `pos` on its line that is not a space or tab.
function skipSpaces(state, line, pos) {
  let at = pos;
  while (at < line.to && isSpace(line.text[at - line.from])) at += 1;
  return at;
}

const sameNode = (a, b) => Boolean(a) && Boolean(b) && a.name === b.name && a.from === b.from && a.to === b.to;

// A parsed list item: its marker, its task box (if it is a task), the column
// its content starts at, and where its prefix (marker, box and the spaces
// after them) ends on its marker line.
function listItemOf(state, item) {
  const listMark = item.firstChild;
  if (!listMark || listMark.name !== 'ListMark') return null;
  const markerLine = state.doc.lineAt(listMark.from);
  const first = listMark.nextSibling;
  const box = first?.name === 'Task' && first.firstChild?.name === 'TaskMarker' && first.firstChild.from < markerLine.to
    ? first.firstChild : null;
  const ordered = item.parent?.name === 'OrderedList';
  const markText = state.sliceDoc(listMark.from, listMark.to);
  const markContent = skipSpaces(state, markerLine, listMark.to);
  const markColumn = columnIn(markerLine.text, listMark.to - markerLine.from);
  const gap = columnIn(markerLine.text, markContent - markerLine.from) - markColumn;
  return {
    node: item,
    listMark,
    box,
    first,
    markerLine,
    list: item.parent?.name,
    kind: box ? 'task' : ordered ? 'ordered' : 'bullet',
    number: ordered ? Number(markText.slice(0, -1)) : null,
    delimiter: ordered ? markText.slice(-1) : null,
    markContent,
    prefixTo: box ? skipSpaces(state, markerLine, box.to) : markContent,
    // CommonMark: content starts after the marker and one to four spaces;
    // with none, or more (indented code), one column after the marker.
    contentColumn: markContent === markerLine.to || gap < 1 || gap > 4 ? markColumn + 1 : markColumn + gap,
  };
}

const joinNames = (names, leaf) => [...names, leaf ?? ''].join(' > ');

// An empty (or all-space) line. It can still be inside a literal block: a
// fenced or indented code block's blank line, an HTML or comment block's, an
// unclosed fence's last line. That line is the block's content, and no block
// command may write into it (UX-WP02-B-F1).
function blankLine(tree, line) {
  let literal = false;
  tree.iterate({
    from: line.from,
    to: line.from,
    enter(node) {
      // Only blocks begun on an earlier line and reaching this one hold it.
      if (literal || node.from >= line.from || node.to < line.from) return false;
      if (LITERAL_LINE_BLOCKS.has(node.name)) {
        literal = true;
        return false;
      }
      return undefined;
    },
  });
  return { line, blank: true, literal, lazy: false, names: '', fullNames: literal ? 'literal' : '' };
}

// How Markdown's parse reads one line (by number). `explicit` holds the
// containers the line carries itself, outermost first (a quote whose `>` it
// has; a list item it is the marker line of, or indented into); `lazy` when it
// is in a container it does not carry. `leafName` is its block as the line
// shows it (a task's lazy continuation is ordinary paragraph text).
function readLine(state, tree, number) {
  const line = state.doc.line(number);
  const last = line.text.search(/\S\s*$/);
  if (last < 0) return blankLine(tree, line);
  const path = [];
  for (let node = tree.resolve(line.from + last, 1); node; node = node.parent) path.push(node);
  path.reverse();
  const containers = [];
  let leaf = null;
  for (const node of path) {
    if (LINE_CONTAINERS.has(node.name)) containers.push(node);
    else if (LINE_BLOCK.test(node.name)) {
      leaf = node;
      break;
    }
  }
  // The marks the line starts with, in order (`>`, `-`, `1.`, `[x]`).
  const marks = [];
  let pos = line.from;
  for (;;) {
    pos = skipSpaces(state, line, pos);
    if (pos >= line.to) break;
    let mark = null;
    for (let node = tree.resolve(pos, 1); node && node.from === pos; node = node.parent) {
      if (LINE_PREFIX_MARKS.has(node.name)) {
        mark = node;
        break;
      }
    }
    if (!mark) break;
    marks.push(mark);
    pos = mark.to;
  }
  const contentFrom = pos;
  const explicit = [];
  const full = [];
  let lazy = false;
  let item = null;
  let index = 0;
  let cursor = line.from;
  for (const node of containers) {
    const info = node.name === 'ListItem' ? listItemOf(state, node) : null;
    if (node.name === 'ListItem') full.push(node.parent, node);
    else full.push(node);
    if (lazy) continue;
    const mark = marks[index];
    if (node.name === 'Blockquote') {
      if (mark?.name === 'QuoteMark') {
        explicit.push(node);
        index += 1;
        cursor = mark.to;
      } else lazy = true;
      continue;
    }
    if (!info) {
      lazy = true;
      continue;
    }
    if (mark?.name === 'ListMark' && mark.from === info.listMark.from) {
      explicit.push(node.parent, node);
      item = info;
      index += 1;
      cursor = mark.to;
      if (marks[index]?.name === 'TaskMarker' && info.box && marks[index].from === info.box.from) {
        cursor = marks[index].to;
        index += 1;
      }
      continue;
    }
    const first = skipSpaces(state, line, cursor);
    if (info.markerLine.number !== number && columnIn(line.text, first - line.from) >= info.contentColumn) {
      explicit.push(node.parent, node);
      item = info;
    } else lazy = true;
  }
  const rawLeaf = leaf?.name ?? null;
  // Only a paragraph continues lazily (CommonMark, and the renderer Notes are
  // shown with); a table the parse continues lazily into a quote reads apart.
  const leafName = !lazy || !rawLeaf ? rawLeaf : /^(?:Paragraph|Task)$/.test(rawLeaf) ? 'Paragraph' : `lazy ${rawLeaf}`;
  const explicitNames = explicit.map((node) => node.name);
  // The containers the parse puts the line in, whether it carries them or
  // continues them lazily (UX-WP02-B-F3): what the toolbar shows it is in.
  const innermostItem = [...containers].reverse().find((node) => node.name === 'ListItem');
  return {
    line,
    blank: false,
    explicit,
    explicitNames,
    leaf,
    leafName,
    lazy,
    marks,
    contentFrom,
    item,
    quoted: explicitNames.includes('Blockquote'),
    inQuote: containers.some((node) => node.name === 'Blockquote'),
    memberKind: innermostItem ? listItemOf(state, innermostItem)?.kind ?? null : null,
    // Content the parse gives no block this reads is never changed.
    literal: LITERAL_LINE_BLOCKS.has(rawLeaf) || (!leaf && contentFrom < line.to),
    setext: SETEXT_HEADING.test(rawLeaf ?? ''),
    names: joinNames(explicitNames, leafName),
    fullNames: joinNames(full.map((node) => node.name), rawLeaf),
    // The container nodes themselves, outermost first, to tell which lines
    // share one (UX-WP02-B-F2 C).
    chain: full,
  };
}

// Line readings of one state, each made once.
function lineReader(state, tree) {
  const read = new Map();
  return (number) => {
    if (!read.has(number)) read.set(number, readLine(state, tree, number));
    return read.get(number);
  };
}

// The lines of the top-level blocks holding lines `from` to `to`.
function topBlockLines(state, tree, from, to) {
  let first = from;
  let last = to;
  for (const number of [from, to]) {
    let node = tree.resolve(state.doc.line(number).from, 1);
    while (node.parent?.parent) node = node.parent;
    if (!node.parent) continue;
    first = Math.min(first, state.doc.lineAt(node.from).number);
    last = Math.max(last, state.doc.lineAt(Math.max(node.from, node.to - 1)).number);
  }
  return [first, last];
}

// Checks a block command against Markdown's parse before it is made. Its edits
// stay within lines, so each line keeps its number. Every line it means to
// change must read as `expected` says afterwards: a line it edits (a blank one
// too) as exactly that, carrying all its containers itself (never swallowed
// into a neighbouring paragraph or list item, nor into a code block); another
// line of an edited list item as that, lazily or not. Every other line of the
// top-level blocks around them must read as it did, by the containers the parse
// puts it in, not only those it shows (UX-WP02-B-F3: a lazy continuation keeps
// its text and changes its block). A blank line stays blank, and stays in a
// code block or out of one. The text of all those lines must keep its meaning:
// see `blockTextKept` (UX-WP02-B-F2).
function blockStructureKept(state, tree, next, nextTree, expected) {
  if (next.doc.lines !== state.doc.lines) return false;
  const before = lineReader(state, tree);
  const after = lineReader(next, nextTree);
  const lines = new Set();
  for (const number of expected.keys()) {
    const from = Math.max(1, number - 1);
    const to = Math.min(state.doc.lines, number + 1);
    for (const [doc, parse] of [[state, tree], [next, nextTree]]) {
      const [first, last] = topBlockLines(doc, parse, from, to);
      for (let line = first; line <= last; line += 1) lines.add(line);
    }
  }
  for (const number of lines) {
    const was = before(number);
    const now = after(number);
    const want = expected.get(number);
    if (want?.edited) {
      // A line emptied (`##`, `>`): text again, never code's.
      if (now.blank) {
        if (now.literal || was.literal) return false;
      } else if (now.names !== want.names || now.lazy) return false;
      continue;
    }
    if (want) {
      if (was.blank || now.blank) continue;
      if (now.fullNames !== want.names) return false;
      continue;
    }
    if (was.blank !== now.blank || was.fullNames !== now.fullNames || (!was.blank && was.names !== now.names)) return false;
  }
  const numbers = [...lines].sort((a, b) => a - b);
  return containersKept(before, after, numbers.filter((number) => !expected.has(number) && !before(number).blank))
    && blockTextKept(state, tree, before, next, nextTree, after, numbers);
}

// How many containers (quotes, lists, list items; outermost first) two lines
// of one parse share: the same nodes, not merely the same kinds.
function sharedContainers(a, b) {
  let depth = 0;
  while (depth < a.chain.length && depth < b.chain.length && sameNode(a.chain[depth], b.chain[depth])) depth += 1;
  return depth;
}

// The untouched lines (sorted numbers, non-blank, each reading as the same
// kinds of container before and after) must keep their containers' relations:
// lines in separate quotes, lists or items are never joined into one, nor lines
// in one divided between two, nor moved to another item (UX-WP02-B-F2 C). A
// container holds a run of lines, so comparing each line with the next
// untouched one compares every pair; the lines the command edits may join or
// leave containers as it asks.
function containersKept(before, after, untouched) {
  for (let index = 1; index < untouched.length; index += 1) {
    const [a, b] = [untouched[index - 1], untouched[index]];
    if (sharedContainers(before(a), before(b)) !== sharedContainers(after(a), after(b))) return false;
  }
  return true;
}

// The block structure a block command writes: the nodes it means to add, take
// off or change, and their marks. Everything else in the text keeps its
// meaning (UX-WP02-B-F2).
const STRUCTURE_NODES = /^(?:Document|Paragraph|Blockquote|BulletList|OrderedList|ListItem|Task|ATXHeading[1-6]|SetextHeading[12])$/;
const STRUCTURE_MARKS = new Set(['HeaderMark', 'QuoteMark', 'ListMark', 'TaskMarker']);

// The column a line's content starts at inside the containers it carries: one
// past its innermost quote's `>` (the optional space after it), or its
// innermost list item's content column. Null when the line carries none of
// its containers' marks itself (a lazy line): it is then read as written.
function containerColumn(reading) {
  if (reading.lazy) return null;
  const inner = reading.explicit[reading.explicit.length - 1];
  if (!inner) return 0;
  if (inner.name === 'ListItem') return reading.item?.contentColumn ?? null;
  const mark = [...reading.marks].reverse().find((each) => each.name === 'QuoteMark');
  return mark ? columnIn(reading.line.text, mark.to - reading.line.from) + 1 : null;
}

// A code line's text as the renderer shows it: its container prefix and then
// up to `strip` columns of indentation (a fence's own indentation, an indented
// block's four) taken off, a tab counting to its next stop; the columns left of
// a tab taken in part are spaces.
function codeLineText(reading, strip) {
  if (reading.blank) return '';
  const { text } = reading.line;
  const base = containerColumn(reading);
  if (base === null) return text;
  const marks = reading.marks.filter((mark) => mark.name !== 'TaskMarker');
  let at = marks.length ? marks[marks.length - 1].to - reading.line.from : 0;
  let column = columnIn(text, at);
  const target = base + strip;
  while (at < text.length && isSpace(text[at]) && column < target) {
    column = text[at] === '\t' ? column + 4 - (column % 4) : column + 1;
    at += 1;
  }
  return ' '.repeat(Math.max(0, column - target)) + text.slice(at);
}

// The text lines of a fenced or indented code block (those in lines [from,
// to] of the reading), as the renderer shows them (UX-WP02-B-F2 B).
function codeBlockLines(state, read, block, from, to) {
  const open = state.doc.lineAt(block.from);
  let first = open.number;
  let last = state.doc.lineAt(Math.max(block.from, block.to - 1)).number;
  let strip = 4;
  if (block.name === 'FencedCode') {
    const fence = block.firstChild;
    const base = containerColumn(read(open.number));
    if (!fence || base === null) return [`\u0003${state.sliceDoc(block.from, block.to)}`];
    strip = Math.max(0, columnIn(open.text, fence.from - open.from) - base);
    first += 1;
    const close = block.lastChild;
    if (close && close.from !== fence.from && close.name === 'CodeMark' && state.doc.lineAt(close.from).number > open.number) last -= 1;
  }
  const lines = [];
  for (let number = first; number <= last; number += 1) {
    const line = state.doc.line(number);
    if (line.to < from || line.from > to) continue;
    lines.push(codeLineText(read(number), strip));
  }
  return lines;
}

// How Markdown reads [from, to) apart from that structure: each character that
// is not a space, with the inline nodes around it (emphasis and its marks, a
// code span, a link, an escape, a code block's text…). A block's marks are not
// characters of it; a `#` or `*` the parse reads otherwise is. Code text is
// read as text, never through the language parsed inside it.
//
// Whitespace that carries meaning is read too (UX-WP02-B-F2 B): a hard break
// (two spaces or a backslash before a line break) is a token of its own, and a
// code block's text is read line by line as the renderer shows it: after its
// line's quote and list prefixes and the block's own indentation, with a tab
// counted to its column (`codeLineText`).
function blockTextReading(state, tree, read, from, to) {
  const text = state.sliceDoc(from, to);
  const chars = [];
  const names = [];
  let pos = from;
  const emit = (end) => {
    const stop = Math.min(end, to);
    if (pos >= stop) return;
    const context = names.filter((name) => !STRUCTURE_NODES.test(name)).join(' ');
    for (; pos < stop; pos += 1) {
      const char = text[pos - from];
      if (!/\s/.test(char)) chars.push(`${char}\u0000${context}`);
    }
  };
  tree.iterate({
    from,
    to,
    enter(node) {
      emit(node.from);
      pos = Math.max(pos, node.from);
      if (STRUCTURE_MARKS.has(node.name)) {
        pos = Math.max(pos, node.to);
        return false;
      }
      if (node.name === 'HardBreak') chars.push(`\u0001HardBreak\u0000${names.filter((name) => !STRUCTURE_NODES.test(name)).join(' ')}`);
      if (node.name === 'FencedCode' || node.name === 'CodeBlock') {
        chars.push(`\u0001${node.name}`);
        for (const line of codeBlockLines(state, read, node.node, from, to)) chars.push(`\u0002${line}`);
      }
      names.push(node.name);
      if (node.name === 'CodeText') {
        emit(node.to);
        names.pop();
        return false;
      }
      return undefined;
    },
    leave(node) {
      emit(node.to);
      names.pop();
    },
  });
  emit(to);
  return chars;
}

// The text of the given lines (sorted numbers, the same in both states) must
// read alike before and after a block command, apart from the structure it
// writes: no literal `###` taken for closing marks, no emphasis, code span or
// link broken across lines or made, no character made a mark (UX-WP02-B-F2).
// Each run of neighbouring lines is read once in each parse.
function blockTextKept(state, tree, before, next, nextTree, after, numbers) {
  const runs = [];
  for (const number of numbers) {
    const last = runs[runs.length - 1];
    if (last && last.to === number - 1) last.to = number;
    else runs.push({ from: number, to: number });
  }
  return runs.every(({ from, to }) => {
    const was = blockTextReading(state, tree, before, state.doc.line(from).from, state.doc.line(to).to);
    const now = blockTextReading(next, nextTree, after, next.doc.line(from).from, next.doc.line(to).to);
    return was.length === now.length && was.every((char, index) => char === now[index]);
  });
}

// A block command that changes nothing because it was declined.
function refuseBlock(view) {
  view.focus();
  return false;
}

// Runs a block command: `plan(state, read)` gives { edits, expected } (each
// expected line: { names, edited }) or null to decline. The edits are checked
// together against the parse; the selections are mapped through them, each
// keeping its direction and the primary its place. A declined command
// (no parse in time, a plan refused, a structure that would change, selections
// that would merge) changes nothing and returns false; one with nothing to
// change dispatches nothing. Otherwise it is one Undo step.
function blockCommand(view, plan) {
  const { state } = view;
  // Without the whole parse, existing formatting cannot be told from none.
  const tree = parsedTree(state);
  if (!tree) return refuseBlock(view);
  const read = lineReader(state, tree);
  // A code, HTML or comment block's blank line in any selection declines the
  // whole command, before the plan may set blank lines aside (UX-WP02-B-F2 A).
  if (coveredLines(state).some((line) => {
    const reading = read(line.number);
    return reading.blank && reading.literal;
  })) return refuseBlock(view);
  const planned = plan(state, read);
  if (!planned) return refuseBlock(view);
  if (planned.edits.length === 0) {
    view.focus();
    return true;
  }
  if (!changesStayApart(planned.edits)) return refuseBlock(view);
  const changes = state.changes(planned.edits);
  if (changes.empty) {
    view.focus();
    return true;
  }
  const next = state.update({ changes }).state;
  const nextTree = parsedTree(next);
  if (!nextTree || !blockStructureKept(state, tree, next, nextTree, planned.expected)) return refuseBlock(view);
  // A caret at an inserted mark moves past it; a selection keeps its text.
  const selection = state.selection.map(changes, 1);
  if (selection.ranges.length !== state.selection.ranges.length) return refuseBlock(view);
  return dispatchFormat(view, { changes, selection });
}

// Every line the selections cover, blank or not, in order. A selection that
// ends at the very start of a line (after a line break) does not cover that
// line.
function coveredLines(state) {
  const seen = new Set();
  const lines = [];
  for (const range of state.selection.ranges) {
    const end = !range.empty && state.doc.lineAt(range.to).from === range.to ? range.to - 1 : range.to;
    const last = state.doc.lineAt(end).number;
    for (let number = state.doc.lineAt(range.from).number; number <= last; number += 1) {
      if (seen.has(number)) continue;
      seen.add(number);
      lines.push(state.doc.line(number));
    }
  }
  return lines.sort((a, b) => a.from - b.from);
}

// The lines a block command acts on: the covered lines, where blank lines
// count only when every covered line is blank. Leaving a blank line out of the
// command never leaves it out of the check: `blockCommand` declines first when
// any covered line, a selection's alone too, is a blank line a block command
// may not write into (UX-WP02-B-F2 A).
function selectedLines(state) {
  const lines = coveredLines(state);
  const written = lines.filter((line) => line.text.trim() !== '');
  return written.length > 0 ? written : lines;
}

// ── Headings ──

// A line's heading level as the commands read it: 1–6 for an ATX heading, 0
// for text that is no heading. Null for a line no heading command may change.
function headingLevelOf(reading) {
  // A blank line in code is the code's (UX-WP02-B-F1).
  if (reading.literal) return null;
  if (reading.blank) return 0;
  if (reading.setext) return null;
  const atx = ATX_HEADING.exec(reading.leafName ?? '');
  return atx ? Number(atx[1]) : 0;
}

// The edits taking an ATX heading's marks off: its opening marks and the
// spaces after them, and any closing marks with the spaces around them.
function headingRemoval(state, reading) {
  const { leaf, line } = reading;
  const marks = leaf.getChildren('HeaderMark');
  const open = marks[0];
  if (!open || open.from !== leaf.from) return null;
  const close = marks.length > 1 ? marks[marks.length - 1] : null;
  const contentFrom = skipSpaces(state, line, open.to);
  if (!close) return [{ from: open.from, to: contentFrom }];
  if (skipSpaces(state, line, close.to) !== line.to) return null;
  let contentTo = close.from;
  while (contentTo > contentFrom && isSpace(line.text[contentTo - 1 - line.from])) contentTo -= 1;
  if (contentTo <= contentFrom) return [{ from: open.from, to: line.to }];
  return [{ from: open.from, to: contentFrom }, { from: contentTo, to: line.to }];
}

// Sets the selected lines to a heading level (1–6 from the menu): an existing
// heading, found from the caret or any part of it, changes level; plain text
// becomes a heading. Choosing the level every selected heading has already, or
// Paragraph (level 0), takes the heading marks off (closing `##` too). Setext
// headings and code are left alone, and the whole command is declined.
export function setHeading(view, level) {
  return blockCommand(view, (state, read) => {
    const units = selectedLines(state).map((line) => read(line.number));
    const levels = units.map(headingLevelOf);
    if (levels.some((current) => current === null)) return null;
    const target = level === 0 || levels.every((current) => current === level) ? 0 : level;
    const edits = [];
    const expected = new Map();
    for (const [index, reading] of units.entries()) {
      const current = levels[index];
      if (current === target) continue;
      const containers = reading.blank ? [] : reading.explicitNames;
      if (current === 0) {
        // Only text becomes a heading: never a task's, a table's or a rule's line.
        if (!reading.blank && reading.leafName !== null && reading.leafName !== 'Paragraph') return null;
        edits.push({ from: reading.blank ? reading.line.from : reading.contentFrom, insert: `${'#'.repeat(target)} ` });
      } else if (target === 0) {
        const removal = headingRemoval(state, reading);
        if (!removal) return null;
        edits.push(...removal);
      } else {
        const open = reading.leaf.firstChild;
        if (!open || open.name !== 'HeaderMark') return null;
        edits.push({ from: open.from, to: open.to, insert: '#'.repeat(target) });
      }
      expected.set(reading.line.number, {
        names: joinNames(containers, target === 0 ? 'Paragraph' : `ATXHeading${target}`),
        edited: true,
      });
    }
    return { edits, expected };
  });
}

// ── Lists and tasks ──

// A list item a command may re-mark: its first block is text (or a heading,
// or nothing yet), not code or another structure the marker's width carries.
const simpleItem = (item) => !item.first || /^(?:Paragraph|Task|ATXHeading[1-6])$/.test(item.first.name);

// Each line of an item (its marker line and the lines indented into it, not
// its nested items' lines) is expected to read as `change` makes it:
// `change(names, at, leafName, isFirstBlock)` gives [names, leafName], where
// names[at] is this item and names[at - 1] its list.
function expectItem(state, read, item, expected, change) {
  const last = state.doc.lineAt(Math.max(item.node.from, item.node.to - 1)).number;
  for (let number = item.markerLine.number; number <= last; number += 1) {
    const reading = read(number);
    if (reading.blank || !reading.item || !sameNode(reading.item.node, item.node)) continue;
    const at = reading.explicit.findIndex((node) => sameNode(node, item.node));
    const first = Boolean(reading.leaf) && sameNode(reading.leaf, item.first);
    const [names, leaf] = change([...reading.explicitNames], at, reading.leafName, first);
    expected.set(number, { names: joinNames(names, leaf), edited: number === item.markerLine.number });
  }
}

const LIST_NODES = { bullet: 'BulletList', ordered: 'OrderedList', task: 'BulletList' };

// Makes the selected lines list items of `kind` (bullet, ordered or task), or,
// when every one already is, plain text again. Existing items are found from
// any of their lines, without selecting their markers; each item is changed
// once however many selections are in it. Existing items of the kind keep
// their marker, number and spacing; new numbers follow the previous selected
// numbered item; existing tasks keep their box exactly ([x], [X], [ ]). Taking
// a task's marks off takes its whole prefix. Lists in code are left alone, and
// a change that would carry nested lists or other blocks with it, or join the
// line to a neighbouring item, is declined whole.
export function toggleList(view, kind) {
  return blockCommand(view, (state, read) => {
    const units = [];
    const seen = new Set();
    for (const line of selectedLines(state)) {
      const reading = read(line.number);
      // Code, its blank lines too (UX-WP02-B-F1), is never re-marked.
      if (reading.literal || (!reading.blank && reading.setext)) return null;
      const key = reading.item ? `item ${reading.item.node.from}` : `line ${line.number}`;
      if (seen.has(key)) continue;
      seen.add(key);
      units.push(reading.item
        ? { item: reading.item, kind: reading.item.kind, from: reading.item.listMark.from }
        : { reading, kind: null, from: line.from });
    }
    units.sort((a, b) => a.from - b.from);
    const all = units.every((unit) => unit.kind === kind);
    const edits = [];
    const expected = new Map();
    const withoutBox = (names, at, leaf, first) => [names, first && leaf === 'Task' ? 'Paragraph' : leaf];
    let counter = null;
    const nextNumber = () => {
      counter = { number: counter ? counter.number + 1 : 1, delimiter: counter?.delimiter ?? '.' };
      return `${counter.number}${counter.delimiter} `;
    };
    for (const unit of units) {
      const { item } = unit;
      if (all) {
        if (!simpleItem(item)) return null;
        edits.push({ from: item.listMark.from, to: item.prefixTo });
        expectItem(state, read, item, expected, (names, at, leaf, first) => {
          names.splice(at - 1, 2);
          return withoutBox(names, at, leaf, first);
        });
        continue;
      }
      if (!item) {
        const { reading } = unit;
        if (kind === 'task' && !reading.blank && reading.leafName !== null && reading.leafName !== 'Paragraph') return null;
        const insert = kind === 'ordered' ? nextNumber() : kind === 'task' ? '- [ ] ' : '- ';
        edits.push({ from: reading.blank ? reading.line.from + reading.line.text.length : reading.contentFrom, insert });
        // A blank line becomes an empty item (an empty task is its box).
        const leaf = kind === 'task' ? 'Task' : reading.blank ? null : reading.leafName;
        expected.set(reading.line.number, {
          names: joinNames([...(reading.blank ? [] : reading.explicitNames), LIST_NODES[kind], 'ListItem'], leaf),
          edited: true,
        });
        continue;
      }
      if (kind === 'ordered' && item.list === 'OrderedList') {
        counter = { number: item.number, delimiter: item.delimiter };
        // A numbered task keeps its number and loses only its box.
        if (item.box) {
          if (!simpleItem(item)) return null;
          edits.push({ from: item.box.from, to: item.prefixTo });
          expectItem(state, read, item, expected, withoutBox);
        }
        continue;
      }
      if (unit.kind === kind) continue;
      if (!simpleItem(item)) return null;
      if (kind === 'task') {
        // A task box goes after a bullet's own marker and spacing; a numbered
        // item becomes a bulleted task.
        if (item.first && item.first.name !== 'Paragraph') return null;
        if (item.list === 'BulletList') {
          edits.push({ from: item.markContent, insert: item.markContent === item.listMark.to ? ' [ ] ' : '[ ] ' });
        } else {
          edits.push({ from: item.listMark.from, to: item.prefixTo, insert: '- [ ] ' });
        }
        expectItem(state, read, item, expected, (names, at, leaf, first) => {
          names[at - 1] = 'BulletList';
          return [names, first && leaf === 'Paragraph' ? 'Task' : leaf];
        });
        continue;
      }
      // Bullet: a bulleted task keeps its own marker and loses only its box.
      if (kind === 'bullet' && item.list === 'BulletList') {
        edits.push({ from: item.box.from, to: item.prefixTo });
      } else {
        edits.push({ from: item.listMark.from, to: item.prefixTo, insert: kind === 'ordered' ? nextNumber() : '- ' });
      }
      expectItem(state, read, item, expected, (names, at, leaf, first) => {
        names[at - 1] = LIST_NODES[kind];
        return withoutBox(names, at, leaf, first);
      });
    }
    return { edits, expected };
  });
}

// ── Quotations ──

// Quotes the selected lines, or, when every one is quoted already, takes one
// `>` (the outermost) off each, found from anywhere in the line. Lines quoted
// already stay as they are when others are quoted. A quoted line whose
// paragraph only lazily continues the quote (no `>` of its own) is not quoted.
// A change that would change code, a table or other lines around it is declined.
export function toggleQuote(view) {
  return blockCommand(view, (state, read) => {
    const units = selectedLines(state).map((line) => read(line.number));
    // A code block's blank line is never quoted on its own (UX-WP02-B-F1); a
    // whole code block may be, when the parse shows its code kept.
    if (units.some((reading) => (reading.blank && reading.literal) || (!reading.blank && reading.setext))) return null;
    const all = units.every((reading) => !reading.blank && reading.quoted);
    const edits = [];
    const expected = new Map();
    for (const reading of units) {
      const { line } = reading;
      if (all) {
        const mark = reading.marks.find((each) => each.name === 'QuoteMark');
        if (!mark) return null;
        edits.push({ from: mark.from, to: mark.to + (state.sliceDoc(mark.to, mark.to + 1) === ' ' ? 1 : 0) });
        const names = [...reading.explicitNames];
        names.splice(names.indexOf('Blockquote'), 1);
        expected.set(line.number, { names: joinNames(names, reading.leafName), edited: true });
        continue;
      }
      if (!reading.blank && reading.quoted) continue;
      edits.push({ from: line.from, insert: '> ' });
      expected.set(line.number, {
        names: reading.blank ? joinNames(['Blockquote'], null) : joinNames(['Blockquote', ...reading.explicitNames], reading.leafName),
        edited: true,
      });
    }
    return { edits, expected };
  });
}

// ── Toolbar states for the block controls (UX-WP02-B) ──
//
// From the parse the editor already keeps (never forced here), over the lines
// the block commands would act on: Quote, Bullet list, Numbered list and Task
// list are 'active' when every such line has that formatting, 'mixed' when
// some do, else 'inactive'. The heading is the level (1–6) every line has, 0
// when every line is text that is no heading (a paragraph, a list item's or a
// task's text, a blank line), null for none of these (code, a table), and
// `mixed` when lines disagree. A lazy continuation line is in the quote or list
// it continues, though without a mark of its own: it makes that format mixed
// (UX-WP02-B-F3). A blank line in code is code (UX-WP02-B-F1).
export const BLOCK_FORMATS = ['quote', 'bullet', 'ordered', 'task'];
const UNREAD_BLOCKS = () => ({
  quote: 'inactive',
  bullet: 'inactive',
  ordered: 'inactive',
  task: 'inactive',
  heading: null,
  headingMixed: false,
  headingLevels: [],
});

function stateHeadingOf(reading) {
  if (reading.blank) return reading.literal ? null : 0;
  const name = reading.leafName ?? '';
  const heading = ATX_HEADING.exec(name) || SETEXT_HEADING.exec(name);
  if (heading) return Number(heading[1]);
  return name === '' || name === 'Paragraph' || name === 'Task' ? 0 : null;
}

export function blockFormatStates(state) {
  const lines = selectedLines(state);
  const last = lines[lines.length - 1];
  if (!last || !syntaxTreeAvailable(state, last.to)) return UNREAD_BLOCKS();
  const tree = syntaxTree(state);
  const counts = { quote: 0, bullet: 0, ordered: 0, task: 0 };
  const members = { quote: 0, bullet: 0, ordered: 0, task: 0 };
  const headings = new Set();
  const read = lines.length;
  for (const line of lines) {
    const reading = readLine(state, tree, line.number);
    if (!reading.blank) {
      if (reading.quoted) counts.quote += 1;
      if (reading.item) counts[reading.item.kind] += 1;
      // A lazy continuation line is in the quote or list the parse puts it in,
      // without a mark of its own (UX-WP02-B-F3).
      if (reading.inQuote) members.quote += 1;
      if (reading.memberKind) members[reading.memberKind] += 1;
    }
    headings.add(stateHeadingOf(reading));
  }
  const result = {};
  for (const format of BLOCK_FORMATS) {
    // Every line carrying the format: active. Some, or lines only continuing
    // it lazily: mixed (in it, though not as its own item or quoted line; the
    // command treats such a line as one of its own). None in it: inactive.
    if (counts[format] === read) result[format] = 'active';
    else result[format] = members[format] > 0 ? 'mixed' : 'inactive';
  }
  result.headingMixed = headings.size > 1;
  result.heading = result.headingMixed ? null : [...headings][0];
  result.headingLevels = [...headings].filter((level) => level !== null).sort((a, b) => a - b);
  return result;
}

// ── Document navigation (WP03B-1) ──
//
// The note's headings, in document order, as the Markdown parse reads them:
// ATX headings 1–6 and Setext headings 1–2, at any depth in quotes and list
// items. Heading-like text the parse gives no heading (in fenced or indented
// code, HTML, escaped `\#`) is no heading. From the first raw-HTML-like block
// on (WP03A-F1), the parse no longer tells where CreatorCrate's renderer puts
// its blocks, so no heading there is listed: `omitted` counts them. Each
// heading is { level, from, to, anchor, line, text }: `anchor` is where the
// caret goes (the start of its text), `line` its one-based first line.
// Null while the parse cannot be finished in time: nothing is listed then,
// rather than a guess.
const HEADING_LABEL_MARKS = new Set(['HeaderMark', 'QuoteMark', 'ListMark']);

// A heading's text without its marks, nor the quote and list marks its later
// lines carry (a Setext heading in a quote), on one line.
function headingLabel(state, tree, node) {
  const marks = [];
  tree.iterate({
    from: node.from,
    to: node.to,
    enter(each) {
      if (HEADING_LABEL_MARKS.has(each.name) && each.from >= node.from && each.to <= node.to) marks.push([each.from, each.to]);
    },
  });
  marks.sort((a, b) => a[0] - b[0]);
  let text = '';
  let at = node.from;
  for (const [from, to] of marks) {
    if (from < at) continue;
    text += `${state.sliceDoc(at, from)} `;
    at = to;
  }
  text += state.sliceDoc(at, node.to);
  // The parse gives a Setext heading's later lines in a quote no quote marks
  // of their own: their `>` prefixes come off here, for the label only.
  let quoted = false;
  for (let parent = node.parent; parent; parent = parent.parent) if (parent.name === 'Blockquote') quoted = true;
  if (quoted) text = text.split('\n').map((line, index) => (index === 0 ? line : line.replace(/^[ \t]*(?:>[ \t]?)*/, ''))).join('\n');
  return text.replace(/\s+/g, ' ').trim();
}

function headingAnchor(state, node) {
  const open = node.firstChild;
  if (!/^ATX/.test(node.name) || !open || open.name !== 'HeaderMark' || open.from !== node.from) return node.from;
  return skipSpaces(state, state.doc.lineAt(node.from), open.to);
}

// `complete` says whether the list can be the note's every heading: from the
// first raw-HTML-like block on (and the block just above it), where Markdown's
// boundaries are uncertain, nothing is listed, whether or not the parse found
// headings there (WP03B-1-F1): the renderer may see headings the parse does
// not, so an empty list there is no proof of none.
export function documentHeadings(state) {
  const tree = parsedTree(state);
  if (!tree) return null;
  const limit = htmlAmbiguityStart(state, tree);
  const headings = [];
  let omitted = 0;
  tree.iterate({
    enter(node) {
      if (LITERAL_LINE_BLOCKS.has(node.name)) return false;
      const match = HEADING_NODE.exec(node.name);
      if (!match) return undefined;
      if (node.from >= limit) omitted += 1;
      else {
        headings.push({
          level: Number(match[1]),
          from: node.from,
          to: node.to,
          anchor: headingAnchor(state, node.node),
          line: state.doc.lineAt(node.from).number,
          text: headingLabel(state, tree, node.node),
        });
      }
      return false;
    },
  });
  return { headings, omitted, complete: limit === Infinity };
}

// Moves the caret to a heading listed from `doc`, scrolled to the top of the
// source: a caret move like any other, so no change, no Undo step and nothing
// to save. False, moving nothing, when the document is no longer `doc`.
export function goToHeading(view, heading, doc) {
  if (!heading || view.state.doc !== doc) return false;
  view.dispatch({
    selection: EditorSelection.cursor(heading.anchor),
    effects: EditorView.scrollIntoView(heading.anchor, { y: 'start', yMargin: 16 }),
    userEvent: 'select.heading',
  });
  return true;
}

// Go to Line reads its input as CodeMirror's own command does: a line number,
// `+n`/`-n` lines from the caret's line, `n%` of the note, and `:column`.
// Null for text it cannot read, and for an empty entry (or a sign or `%`
// alone), which names no line. Otherwise the line asked for, the line it goes
// to (the command keeps to the note's first and last lines) and `pos`, the
// caret's place there (the column kept to the line's length). All of it is
// read from `state` alone: its caret for `+n`, `-n` and `:column`, its lines
// for the rest, so the place is always inside that very document.
const GOTO_LINE = /^([+-])?(\d+)?(:\d+)?(%)?$/;

export function gotoLineTarget(state, text) {
  const value = String(text ?? '').trim();
  const match = GOTO_LINE.exec(value);
  if (!match || (!match[2] && !match[3])) return null;
  const [, sign, digits, column, percent] = match;
  const lines = state.doc.lines;
  const current = state.doc.lineAt(state.selection.main.head).number;
  let line = digits ? Number(digits) : current;
  if (digits && percent) {
    let share = line / 100;
    if (sign) share = share * (sign === '-' ? -1 : 1) + current / lines;
    line = Math.round(lines * share);
  } else if (digits && sign) {
    line = line * (sign === '-' ? -1 : 1) + current;
  }
  const target = Math.max(1, Math.min(lines, line));
  const col = column ? Number(column.slice(1)) : 0;
  const docLine = state.doc.line(target);
  const pos = docLine.from + Math.max(0, Math.min(col, docLine.length));
  return { line, target, lines, column: col, pos, clamped: target !== line };
}

// Who an Enter in Go to Line's form belongs to (WP03B-1-F2): 'composition'
// while an IME composition is active (isComposing, or the 229 key code a
// browser gives a key the input method took), when it confirms the
// composition and nothing else; 'panel' for an ordinary Enter, which goes to
// the line; null for any other key. CodeMirror's form reads key code 13 as
// Enter whatever `key` says, so that code counts as Enter too.
export function gotoLineEnterOwner(event) {
  if (!event || (event.key !== 'Enter' && event.keyCode !== 13)) return null;
  return event.isComposing || event.keyCode === 229 ? 'composition' : 'panel';
}

// The submissions a composing Enter turns down (WP03B-1-F3), kept by the
// Go to Line form that took the Enter: only that form's implicit submission,
// in the task of the composing keydown or keypress, is turned down. Another
// form (a panel opened since, in this task or later) submits as ever. A
// form's hold ends with its task, or when the form goes (released); the end
// of an older hold's task never ends a hold that replaced it.
export function gotoLineCompositionHolds({ schedule = setTimeout, cancel = clearTimeout } = {}) {
  const holds = new Map();
  const release = (form) => {
    const entry = holds.get(form);
    if (!entry) return;
    holds.delete(form);
    cancel(entry.timer);
  };
  return {
    hold(form) {
      if (!form) return;
      release(form);
      const entry = { timer: 0 };
      entry.timer = schedule(() => {
        if (holds.get(form) === entry) holds.delete(form);
      });
      holds.set(form, entry);
    },
    holds: (form) => Boolean(form) && holds.has(form),
    release,
    releaseAll() {
      for (const form of [...holds.keys()]) release(form);
    },
  };
}

// The scroll a Go to Line panel's reveal has under way (WP03B-1-F2). Only a
// smooth one is kept: an instant scroll is over when it is asked for. It is
// the panel's until it ends (scrollend), the writer takes the scroll (wheel,
// touch, or a press on the scroll region itself, its scrollbar), anything
// else this editor asks of the scroll replaces it (begin), or its time is
// up. Settling it, when its panel closes or goes with its state, stops the
// region where it is (an instant scroll to the place it has reached, which
// ends a smooth one), so nothing carries on to the closed panel's place;
// any scroll after that, the source's among them, is free to run.
export function createRevealScroll({ timeout = 2000 } = {}) {
  let owned = null;
  const release = () => {
    if (!owned) return;
    const { region, end, onPress, timer } = owned;
    owned = null;
    clearTimeout(timer);
    for (const type of ['scrollend', 'wheel', 'touchstart']) region.removeEventListener(type, end);
    region.removeEventListener('pointerdown', onPress);
  };
  return {
    // A new scroll of `region`; `smooth`, the panel's to settle.
    begin(region, { smooth = false } = {}) {
      release();
      if (!smooth || !region) return;
      const end = () => { if (owned?.region === region) release(); };
      const onPress = (event) => { if (event.target === region) end(); };
      owned = { region, end, onPress, timer: setTimeout(end, timeout) };
      for (const type of ['scrollend', 'wheel', 'touchstart']) region.addEventListener(type, end, { passive: true });
      region.addEventListener('pointerdown', onPress, { passive: true });
    },
    // Stops the panel's scroll where it is; true when there was one.
    settle() {
      if (!owned) return false;
      const { region } = owned;
      release();
      region.scrollTo({ top: region.scrollTop, behavior: 'instant' });
      return true;
    },
    release,
    get active() { return Boolean(owned); },
  };
}

const URL_LIKE = /^(?:https?:\/\/|mailto:)\S+$/i;
// Parsed nodes Link reads as an existing link or link-like text.
const LINK_NODES = new Set(['Link', 'Image', 'Autolink']);

// An existing inline link's editable destination, read from Markdown's parse
// (UX-WP02-C): `[label](destination "title")`. The destination is the URL
// node after the `(` mark, without the `<` `>` of an angle-bracket one; an
// empty one (`[label]()`) is the place between the parentheses. A reference
// link (`[label][ref]`, `[label]`) has no destination here: null.
function linkDestination(state, link) {
  const marks = [];
  let url = null;
  let other = false;
  for (let child = link.firstChild; child; child = child.nextSibling) {
    if (child.name === 'LinkMark') marks.push(child);
    else if (child.name === 'LinkLabel') other = true;
  }
  if (other || marks.length !== 4) return null;
  const [open, close, paren, end] = marks;
  if (state.sliceDoc(open.from, open.to) !== '[' || state.sliceDoc(close.from, close.to) !== ']'
    || state.sliceDoc(paren.from, paren.to) !== '(' || state.sliceDoc(end.from, end.to) !== ')'
    || paren.from !== close.to || end.to !== link.to) return null;
  // The parts between `(` and `)`: an optional URL, then an optional title.
  for (let child = paren.nextSibling; child && child.from < end.from; child = child.nextSibling) {
    if (child.name === 'URL' && !url && child.from >= paren.to) url = child;
    else if (child.name !== 'LinkTitle') return null;
  }
  if (!url) {
    // Only an empty or blank destination with no title is a place to type.
    if (link.getChild('LinkTitle') || state.sliceDoc(paren.to, end.from).trim() !== '') return null;
    return { from: paren.to, to: paren.to };
  }
  const text = state.sliceDoc(url.from, url.to);
  if (text.startsWith('<')) {
    if (text.length < 2 || !text.endsWith('>')) return null;
    return { from: url.from + 1, to: url.to - 1 };
  }
  return { from: url.from, to: url.to };
}

// A shortcut reference's label (`[label]`, with no `[ref]`, `()` or title
// after it), or null for any other link.
function shortcutLabel(state, link) {
  const marks = [];
  for (let child = link.firstChild; child; child = child.nextSibling) {
    if (child.name === 'LinkMark') marks.push(child);
    else if (child.name === 'LinkLabel' || child.name === 'URL' || child.name === 'LinkTitle') return null;
  }
  if (marks.length !== 2) return null;
  const [open, close] = marks;
  if (open.from !== link.from || close.to !== link.to
    || state.sliceDoc(open.from, open.to) !== '[' || state.sliceDoc(close.from, close.to) !== ']') return null;
  return state.sliceDoc(open.to, close.from);
}

// A reference label as the renderer (markdown-it) matches it: trimmed, inner
// whitespace one space, case ignored. Only plain ASCII labels without
// backslashes are read; anything else (Unicode case folding, escapes) is
// unsure: null.
function referenceKey(label) {
  if (!/^[\t\n\r\x20-\x7e]*$/.test(label) || label.includes('\\')) return null;
  const key = label.trim().replace(/\s+/g, ' ').toLowerCase();
  return key === '' ? null : key;
}

// Whether a shortcut-reference-shaped Link is certainly literal text (`[x]`
// with no `[x]: …` definition anywhere): only then may Link treat it as text
// (UX-WP02-C-F1). A matching definition, an unsure label or definition, or
// definition-like text the parse did not read as one: not literal (declined).
// Read only when a command meets such a Link.
function literalShortcut(state, tree, link) {
  const label = shortcutLabel(state, link);
  if (label === null) return false;
  const key = referenceKey(label);
  if (key === null) return false;
  let sure = true;
  tree.iterate({
    enter(node) {
      if (!sure) return false;
      if (node.name === 'LinkReference') {
        const labelNode = node.node.getChild('LinkLabel');
        const text = labelNode ? state.sliceDoc(labelNode.from, labelNode.to) : '';
        const other = /^\[[\s\S]*\]$/.test(text) ? referenceKey(text.slice(1, -1)) : null;
        if (other === null || other === key) sure = false;
        return false;
      }
      return CODE_BLOCK_CONTAINERS.has(node.name) ? undefined : false;
    },
  });
  if (!sure) return false;
  // Text anywhere that could define this label (in a form the parse did not
  // read as a definition) leaves it unsure.
  const words = key.split(' ').map((word) => word.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'));
  return !new RegExp(`\\[\\s*${words.join('\\s+')}\\s*\\]\\s*:`, 'i').test(state.doc.toString());
}

// Inline nodes a shortcut-shaped Link may sit in within its block's text.
const LINK_LABEL_WRAPPERS = new Set(['Emphasis', 'StrongEmphasis', 'Strikethrough', 'Superscript', 'Subscript', 'Link', 'Image']);
// Inline nodes whose brackets are never link syntax.
const BRACKET_LITERAL_NODES = new Set(['InlineCode', 'HTMLTag', 'Autolink', 'Comment', 'ProcessingInstruction']);

// A Link whose brackets may be a bracketed label's text (UX-WP02-C-F3): a
// shortcut (`[x]`), full (`[x][y]`) or collapsed (`[x][]`) reference shape,
// with no destination or title of its own. The parse reads `[[x][y]](dest)`
// as such a Link with the outer brackets and destination left as text.
function bracketLabelAnchor(state, link) {
  const marks = [];
  let label = null;
  for (let child = link.firstChild; child; child = child.nextSibling) {
    if (child.name === 'LinkMark') marks.push(child);
    else if (child.name === 'LinkLabel' && !label) label = child;
    else if (child.name === 'LinkLabel' || child.name === 'URL' || child.name === 'LinkTitle') return false;
  }
  if (marks.length !== 2) return false;
  const [open, close] = marks;
  if (open.from !== link.from || state.sliceDoc(open.from, open.to) !== '['
    || state.sliceDoc(close.from, close.to) !== ']') return false;
  if (!label) return close.to === link.to;
  const text = state.sliceDoc(label.from, label.to);
  return label.from === close.to && label.to === link.to && text.startsWith('[') && text.endsWith(']');
}

// The end of `(destination)` or `[ref]` starting at `i` in a block's text;
// the block's end when unsure.
function bracketDestinationEnd(text, i) {
  for (let depth = 0; i < text.length; i += 1) {
    const ch = text[i];
    if (ch === '\\') i += 1;
    else if (ch === '"' || ch === '\'' || ch === '<' || ch === '`') return text.length;
    else if (ch === '(') depth += 1;
    else if (ch === ')') {
      if (depth === 0) return i + 1;
      depth -= 1;
    }
  }
  return text.length;
}
function bracketReferenceEnd(text, i) {
  for (; i < text.length; i += 1) {
    if (text[i] === '\\') i += 1;
    else if (text[i] === '[') return text.length;
    else if (text[i] === ']') return i + 1;
  }
  return text.length;
}

// Where a bracket-label anchor's brackets lie inside a link of their own
// (UX-WP02-C-F2, F3): `[[x]](dest)`, `[a [x]](dest)`, `[[x]][ref]`,
// `[[x][y]](dest)`, `[[x][]](dest)`. The parse reads only the inner Link
// there, with no node joining the outer brackets to the destination, yet the
// renderer shows one link labelled with the bracketed text. Read from the
// local source: each bracket still open around the Link, in its block's text,
// whose closing `]` is followed by `(` or `[`. The span runs from that `[` to
// the destination's `)` (or the reference's `]`); a destination with a title,
// angle brackets or code marks, or one not closed, runs to the end of the
// block. Conservative: such text that is not in fact a link is declined too,
// never broken.
//
// Only blocks that some selection in `ranges` reaches are read (a span never
// leaves its block), and each such block is read once for all its anchors:
// one pass marks its bracket characters, one forward and one backward pass
// match them. Returns the spans, with the blocks read and the anchors found.
export function bracketLabelLinkSpans(state, tree, ranges) {
  const reaches = (from, to) => ranges.some((range) => range.from <= to && from <= range.to);
  // The anchors of each reachable block. A node no selection reaches is
  // skipped, unless it is inline formatting inside a reachable block.
  const byBlock = new Map();
  let anchors = 0;
  tree.iterate({
    enter(node) {
      if (node.name === 'Link') {
        if (!bracketLabelAnchor(state, node.node)) return false;
        let block = node.node.parent;
        while (block && LINK_LABEL_WRAPPERS.has(block.name)) block = block.parent;
        if (!block || !reaches(block.from, block.to)) return false;
        const key = `${block.from}:${block.to}`;
        if (!byBlock.has(key)) byBlock.set(key, { block, links: [] });
        byBlock.get(key).links.push(node.node);
        anchors += 1;
        return false;
      }
      if (reaches(node.from, node.to)) return undefined;
      return LINK_LABEL_WRAPPERS.has(node.name) ? undefined : false;
    },
  });
  const spans = [];
  const blocks = [];
  for (const { block, links } of byBlock.values()) {
    blocks.push({ from: block.from, to: block.to });
    const base = block.from;
    const text = state.sliceDoc(block.from, block.to);
    const literalAt = new Uint8Array(text.length);
    tree.iterate({
      from: block.from,
      to: block.to,
      enter(inner) {
        if (!BRACKET_LITERAL_NODES.has(inner.name)) return undefined;
        for (let p = Math.max(inner.from, block.from); p < Math.min(inner.to, block.to); p += 1) literalAt[p - base] = 1;
        return false;
      },
    });
    // 1 for a `[`, 2 for a `]` that is link syntax: not literal, not escaped.
    const bracketAt = new Uint8Array(text.length);
    for (let i = 0, slashes = 0; i < text.length; i += 1) {
      const ch = text[i];
      if ((ch === '[' || ch === ']') && slashes % 2 === 0 && !literalAt[i]) bracketAt[i] = ch === '[' ? 1 : 2;
      slashes = ch === '\\' ? slashes + 1 : 0;
    }
    links.sort((a, b) => a.from - b.from);
    // The brackets still open before each anchor, nearest first.
    const openersOf = [];
    for (let i = 0, k = 0, stack = []; k < links.length; i += 1) {
      while (k < links.length && links[k].from - base === i) {
        openersOf[k] = stack.slice().reverse();
        k += 1;
      }
      if (i >= text.length) break;
      if (bracketAt[i] === 1) stack.push(i);
      else if (bracketAt[i] === 2 && stack.length > 0) stack.pop();
    }
    // The brackets still unopened after each anchor, nearest first.
    const closersOf = [];
    for (let i = text.length, k = links.length - 1, stack = []; k >= 0; i -= 1) {
      while (k >= 0 && links[k].to - base === i) {
        closersOf[k] = stack.slice().reverse();
        k -= 1;
      }
      if (i <= 0) break;
      if (bracketAt[i - 1] === 2) stack.push(i - 1);
      else if (bracketAt[i - 1] === 1 && stack.length > 0) stack.pop();
    }
    const ends = new Map();
    const seen = new Set();
    for (let k = 0; k < links.length; k += 1) {
      const openers = openersOf[k] ?? [];
      const closers = closersOf[k] ?? [];
      for (let j = 0; j < Math.min(openers.length, closers.length); j += 1) {
        const closer = closers[j];
        const after = text[closer + 1];
        if (after !== '(' && after !== '[') continue;
        if (!ends.has(closer)) {
          ends.set(closer, after === '(' ? bracketDestinationEnd(text, closer + 2) : bracketReferenceEnd(text, closer + 2));
        }
        const key = `${openers[j]}:${ends.get(closer)}`;
        if (seen.has(key)) continue;
        seen.add(key);
        spans.push({ from: base + openers[j], to: base + ends.get(closer) });
      }
    }
  }
  return { spans, blocks, anchors };
}

// How Link reads one selection (UX-WP02-C): inside an existing inline link
// (a caret strictly within it, or a selection anywhere within it, the whole
// link included) it selects that link's destination; inside an image, an
// autolink or a reference link it is declined, never a link made inside
// another; a selection that reaches into or holds a link is declined too;
// anything else makes a new link, as before. Bracketed text the parse reads as
// a shortcut reference with no definition (`[x]`) is text, as the renderer
// shows it (UX-WP02-C-F1): a caret in it, a selection within its label or
// one holding all of it makes a link as before; one taking only its bracket
// is declined.
function linkContext(state, tree, range, literal) {
  const { from, to } = range;
  const caret = from === to;
  const within = (node) => (caret ? node.from < from && from < node.to : node.from <= from && to <= node.to);
  const strictly = (node) => within(node) && (caret || node.from < from || to < node.to);
  // A selection keeps literal bracketed text's meaning when it holds all of
  // it or lies within its label.
  const literalKept = (node) => (from <= node.from && node.to <= to) || (node.from < from && to < node.to);
  let link = null;
  for (let node = caret ? tree.resolveInner(from, 1) : nodeSpanning(tree, from, to); node; node = node.parent) {
    if (!LINK_NODES.has(node.name)) continue;
    // Within an image (its text is literal) or an autolink: not editable
    // here. A whole image selected may still become a link's text.
    if (node.name !== 'Link') {
      if (strictly(node)) return { kind: 'decline' };
      continue;
    }
    if (!within(node)) continue;
    if (literal(node)) {
      if (!caret && !literalKept(node)) return { kind: 'decline' };
      continue;
    }
    link ??= node;
  }
  if (link) {
    const destination = linkDestination(state, link);
    return destination ? { kind: 'edit', destination } : { kind: 'decline' };
  }
  if (!caret) {
    // A selection holding or reaching into a link (or partly into an image)
    // would put a link inside a link.
    let reaches = false;
    tree.iterate({
      from,
      to,
      enter(node) {
        if (reaches || node.to <= from || node.from >= to) return reaches ? false : undefined;
        if (node.name === 'Link') reaches = !(literal(node.node) && literalKept(node));
        else if (node.name === 'Autolink') reaches = true;
        else if (node.name === 'Image' && (node.from < from || node.to > to)) reaches = true;
        return reaches ? false : undefined;
      },
    });
    if (reaches) return { kind: 'decline' };
  }
  return { kind: 'create' };
}

// Link (toolbar and Ctrl+K). Inside an existing inline link, the command
// selects its destination to type or paste over, changing no source and
// adding no Undo step (UX-WP02-C). Elsewhere, selected text becomes the link
// text with its address selected to type or paste over; a selected address
// becomes the address. Every selection is read from the whole parse first:
// without it, or with selections mixing existing links and new ones, with two
// selections in one link, or in a link it cannot edit, nothing changes and the
// command returns false.
export function insertLink(view) {
  const { state } = view;
  const tree = parsedTree(state);
  if (!tree) return refuseLink(view);
  // Whether a Link is literal text, read once per Link for every selection.
  const literals = new Map();
  const literal = (node) => {
    const key = `${node.from}:${node.to}`;
    if (!literals.has(key)) literals.set(key, literalShortcut(state, tree, node));
    return literals.get(key);
  };
  // Inside a link labelled with bracketed text (`[[x]](dest)`, `[[x][y]](dest)`),
  // which the parse does not read as one link: declined, never a link made
  // inside it (UX-WP02-C-F2, F3). A caret at its edge or a selection only
  // touching it is outside it. Read for the blocks the selections reach.
  const { spans } = bracketLabelLinkSpans(state, tree, state.selection.ranges);
  const inSpan = ({ from, to }) => spans.some((span) => (from === to
    ? span.from < from && from < span.to
    : from < span.to && span.from < to));
  if (state.selection.ranges.some(inSpan)) return refuseLink(view);
  const contexts = state.selection.ranges.map((range) => linkContext(state, tree, range, literal));
  if (contexts.some((context) => context.kind === 'decline')) return refuseLink(view);
  const edits = contexts.filter((context) => context.kind === 'edit');
  if (edits.length > 0) {
    if (edits.length !== contexts.length) return refuseLink(view);
    const keys = new Set(edits.map(({ destination }) => `${destination.from}:${destination.to}`));
    // Two selections in one link would become one: declined, not merged.
    if (keys.size !== edits.length) return refuseLink(view);
    const selection = EditorSelection.create(
      edits.map(({ destination }) => EditorSelection.range(destination.from, destination.to)),
      state.selection.mainIndex,
    );
    if (selection.ranges.length !== edits.length) return refuseLink(view);
    // A selection, not an edit: no change, no Undo step, nothing to save.
    view.dispatch({ selection, scrollIntoView: true, userEvent: 'select' });
    view.focus();
    return true;
  }
  return dispatchFormat(view, state.changeByRange((range) => {
    const text = state.sliceDoc(range.from, range.to);
    if (URL_LIKE.test(text.trim())) {
      const label = 'link text';
      return {
        changes: { from: range.from, to: range.to, insert: `[${label}](${text.trim()})` },
        range: EditorSelection.range(range.from + 1, range.from + 1 + label.length),
      };
    }
    const label = text || 'link text';
    const address = 'https://';
    const insert = `[${label}](${address})`;
    const urlFrom = range.from + label.length + 3;
    return {
      changes: { from: range.from, to: range.to, insert },
      range: text
        ? EditorSelection.range(urlFrom, urlFrom + address.length)
        : EditorSelection.range(range.from + 1, range.from + 1 + label.length),
    };
  }));
}

// A fenced block's opening fence, read from Markdown's own parse: its first
// CodeMark is the fence wherever the line starts (indented, or after the `> `
// of a quote or a list item's marker). The language is the info string's first
// word; the rest of the info string is kept.
export function fencedCodeAt(state, pos = state.selection.main.head) {
  const node = syntaxAncestor(state, pos, 'FencedCode');
  return node ? fenceReading(state, node) : null;
}

function fenceReading(state, node) {
  const mark = node.firstChild;
  if (!mark || mark.name !== 'CodeMark') return { node, safe: false };
  const fenceText = state.sliceDoc(mark.from, mark.to);
  if (!/^(?:`{3,}|~{3,})$/.test(fenceText)) return { node, safe: false };
  const line = state.doc.lineAt(mark.from);
  const rest = state.sliceDoc(mark.to, line.to);
  // A backtick fence's info string has no backticks (else it is not a fence).
  if (fenceText[0] === '`' && rest.includes('`')) return { node, safe: false };
  const info = /^[ \t]*(\S*)/.exec(rest);
  const infoFrom = mark.to + (info[0].length - info[1].length);
  // A first word like `title="x"` or `{.a}` is metadata, not a language: a
  // language set later goes in front of it.
  if (/[="'{}]/.test(info[1])) {
    return { node, safe: true, language: '', infoFrom, infoTo: infoFrom, metadata: true, separator: ' ' };
  }
  // Metadata after the language (` title="x"`), which stays as it is.
  const metadata = rest.slice(info[0].length).trim() !== '';
  return { node, safe: true, language: info[1], infoFrom, infoTo: infoFrom + info[1].length, metadata, separator: '' };
}

// The info string's first word is the language; with metadata after it, Plain
// text keeps this word there so the metadata never becomes the language.
export const PLAIN_TEXT_LANGUAGE = 'text';

// The Code block menu option a readable fence already is (UX-WP02-C): Plain
// text ('') for no language, a metadata-only info string or a `text` fence;
// a language's id for its name, alias or the highlighter's own fuzzy match
// (`py`, `python3` are Python), as the help strip reads it; null for a
// language the menu does not offer.
function codeOptionOf(fence) {
  if (fence.language === '' || fence.language === PLAIN_TEXT_LANGUAGE) return '';
  const known = highlightedCodeLanguage(fence.language);
  if (!known) return null;
  return CODE_LANGUAGES.find(({ name }) => name === known.name)?.id ?? null;
}

// The fenced block holding `pos`: a caret anywhere from its first character
// to its last (as the menu has always read it); a selection's start before
// the block's end, its end after the block's start.
function fencedBlockAt(tree, pos, edge) {
  for (const side of [-1, 1]) {
    for (let node = tree.resolveInner(pos, side); node; node = node.parent) {
      if (node.name !== 'FencedCode') continue;
      if (edge === 'start' ? node.from <= pos && pos < node.to
        : edge === 'end' ? node.from < pos && pos <= node.to
          : node.from <= pos && pos <= node.to) return node;
    }
  }
  return null;
}

// The lines a new code block would hold for a selection: from its first line
// to its last, a selection ending at a line's start not reaching that line.
function codeLinesOf(state, range) {
  const first = state.doc.lineAt(range.from);
  const last = range.empty ? first
    : state.doc.lineAt(Math.max(range.from, range.to - (state.doc.lineAt(range.to).from === range.to ? 1 : 0)));
  return { first, last };
}

// The fenced blocks overlapping from..to, read from the parse's block
// containers only (never inside paragraphs or other blocks).
function fencedBlocksIn(tree, from, to) {
  const found = [];
  tree.iterate({
    from,
    to,
    enter(node) {
      if (node.name === 'FencedCode') {
        if (node.from < to && node.to > from) found.push(node.node);
        return false;
      }
      return CODE_BLOCK_CONTAINERS.has(node.name) ? undefined : false;
    },
  });
  return found;
}

// Where each selection is for the Code block menu: within one fenced block
// ('in', with that block), with no fenced block anywhere on its lines ('out'),
// or else reaching into, past or around one or more ('cross', with `nodes`:
// every block it touches), which the menu never guesses about. The whole
// selection is read, not only its ends (UX-WP02-C-F1): a selection holding a
// whole block and text around it is not ordinary text.
function codeSelections(state, tree) {
  return state.selection.ranges.map((range) => {
    if (range.empty) {
      const node = fencedBlockAt(tree, range.head, 'caret');
      if (node) return { kind: 'in', node, range };
    } else {
      const nodes = fencedBlocksIn(tree, range.from, range.to);
      if (nodes.length === 1) {
        const start = fencedBlockAt(tree, range.from, 'start');
        const end = fencedBlockAt(tree, range.to, 'end');
        if (sameNode(start, nodes[0]) && sameNode(end, nodes[0])) return { kind: 'in', node: nodes[0], range };
      }
      if (nodes.length > 0) return { kind: 'cross', range, nodes };
    }
    // A new block would hold these whole lines: none may hold part of a fence.
    const { first, last } = codeLinesOf(state, range);
    const nodes = fencedBlocksIn(tree, first.from, last.to);
    return nodes.length === 0 ? { kind: 'out', range } : { kind: 'cross', range, nodes };
  });
}

const UNREAD_CODE = () => ({
  read: false, blocks: 0, current: undefined, mixed: false, options: [], others: [], unsafe: false, partial: false, mainFence: null,
});

// The Code block menu's state at the selections (UX-WP02-C), from the parse
// CodeMirror has published (never a new parse; nothing is read until it
// reaches every selection). `blocks` counts the distinct fenced blocks the
// selections are in; `current` is the one option they all are (Plain text is
// ''), only when every selection is in a block; `options` are the offered
// options any of them is; `others` the languages the menu does not offer, as
// written; `unsafe` when a fence cannot be read; `partial` when a selection is
// outside every block or only partly in one; `mixed` when the selections
// disagree; `mainFence` the primary selection's block's fence, if any.
export function codeLanguageStates(state) {
  const upto = Math.min(state.doc.length, Math.max(...state.selection.ranges.map((range) => state.doc.lineAt(range.to).to)) + 1);
  if (!syntaxTreeAvailable(state, upto)) return UNREAD_CODE();
  const reads = codeSelections(state, syntaxTree(state));
  const seen = new Map();
  // A selection reaching into or around blocks shows them too (as mixed:
  // they and the text with them disagree), never ordinary text (UX-WP02-C-F1).
  for (const read of reads) {
    for (const node of read.kind === 'in' ? [read.node] : read.nodes ?? []) {
      if (!seen.has(node.from)) seen.set(node.from, fenceReading(state, node));
    }
  }
  const result = { ...UNREAD_CODE(), read: true, blocks: seen.size, partial: reads.some((read) => read.kind !== 'in') };
  const kinds = new Set();
  for (const fence of seen.values()) {
    if (!fence.safe) {
      result.unsafe = true;
      kinds.add('unsafe');
      continue;
    }
    const option = codeOptionOf(fence);
    if (option === null) {
      const shown = fence.language.length > DETAIL_LENGTH ? `${fence.language.slice(0, DETAIL_LENGTH - 1)}…` : fence.language;
      if (!result.others.includes(shown)) result.others.push(shown);
      kinds.add(`other:${fence.language}`);
    } else {
      if (!result.options.includes(option)) result.options.push(option);
      kinds.add(option);
    }
  }
  result.current = seen.size > 0 && !result.partial && kinds.size === 1 && result.options.length === 1 ? result.options[0] : null;
  // The selections disagree: blocks of different kinds, or blocks and text.
  result.mixed = seen.size > 0 && (kinds.size > 1 || result.partial);
  const main = reads[state.selection.mainIndex];
  result.mainFence = main.kind === 'in' ? seen.get(main.node.from) : null;
  return result;
}

// Inside fenced blocks, sets each block's language once (however many
// selections are in it), all in one Undo step, or none; elsewhere, puts the
// selected lines (or a new empty line) in a fenced block of that language. A
// block whose opening fence cannot be read safely is left as it is; so is
// every block when some selections are outside them or only partly in one,
// or when the parse is not ready (false: nothing changed). Choosing the
// option a block already is changes nothing and adds no Undo step.
export function setCodeBlockLanguage(view, language) {
  const { state } = view;
  const tree = parsedTree(state);
  if (!tree) return false;
  const reads = codeSelections(state, tree);
  if (reads.some((read) => read.kind === 'cross')) return false;
  const inside = reads.filter((read) => read.kind === 'in');
  if (inside.length > 0) {
    if (inside.length !== reads.length) return false;
    const changes = [];
    const done = new Set();
    for (const { node } of inside) {
      if (done.has(node.from)) continue;
      done.add(node.from);
      const fence = fenceReading(state, node);
      if (!fence.safe) return false;
      // Already so (a `text` fence is Plain text already, `py` is Python):
      // nothing to change for this block.
      if (codeOptionOf(fence) === language) continue;
      const word = language === '' && fence.metadata ? PLAIN_TEXT_LANGUAGE : language;
      if (word === fence.language) continue;
      const insert = word === '' ? '' : `${word}${fence.separator}`;
      changes.push({ from: fence.infoFrom, to: fence.infoTo, insert });
    }
    if (changes.length === 0) {
      view.focus();
      return true;
    }
    if (!changesStayApart(changes)) return false;
    const changeSet = state.changes(changes);
    // Every selection keeps its text and direction; two that would meet are
    // declined, never merged.
    const selection = EditorSelection.create(
      state.selection.ranges.map((range) => range.map(changeSet)),
      state.selection.mainIndex,
    );
    if (selection.ranges.length !== state.selection.ranges.length) return false;
    return dispatchFormat(view, { changes: changeSet, selection });
  }
  // A new block is made for one selection only: with several, the others
  // would be lost (UX-WP02-C-F1), so nothing changes.
  if (state.selection.ranges.length > 1) return false;
  const { main } = state.selection;
  const { first, last } = codeLinesOf(state, main);
  const body = main.empty ? '' : state.sliceDoc(first.from, last.to);
  const longest = Math.max(2, ...Array.from(body.matchAll(/`{3,}/g), (match) => match[0].length));
  const fenceMark = '`'.repeat(longest + 1);
  const open = `${fenceMark}${language}\n`;
  if (main.empty && first.text.trim() !== '') {
    // After the current line, on lines of its own.
    const insert = `\n${open}\n${fenceMark}`;
    const caret = first.to + 1 + open.length;
    return dispatchFormat(view, { changes: { from: first.to, insert }, selection: EditorSelection.cursor(caret) });
  }
  const insert = `${open}${body}\n${fenceMark}`;
  const bodyFrom = first.from + open.length;
  return dispatchFormat(view, {
    changes: { from: first.from, to: last.to, insert },
    selection: main.empty ? EditorSelection.cursor(bodyFrom) : EditorSelection.range(bodyFrom, bodyFrom + body.length),
  });
}

// ── Horizontal rule (WP03A) ──
//
// A `---` line of its own, with a blank line before it whenever text precedes
// it (directly under a paragraph line `---` would make that line a Setext
// heading) and a blank line after it whenever text follows. On a blank line
// the rule takes that line and the caret goes after it; in a heading,
// paragraph, rule or table the rule goes after that whole block, never
// splitting it, and the selection is kept. Anything inside a quote or list,
// a code, HTML or comment block, or any other block is declined (false,
// nothing changed), as are several selections and a parse not ready in time.
// The edit is checked against Markdown's parse before it is made: the new
// line must read as a top-level rule, and every other top-level block must
// keep its kind and its exact source.
const HORIZONTAL_RULE = '---';
const RULE_AFTER_BLOCKS = /^(?:Paragraph|ATXHeading[1-6]|SetextHeading[12]|HorizontalRule|Table)$/;

// The document's top-level blocks: kind and exact source, in order.
function topLevelBlocks(state, tree) {
  const blocks = [];
  for (let node = tree.topNode.firstChild; node; node = node.nextSibling) {
    blocks.push({ name: node.name, from: node.from, text: state.sliceDoc(node.from, node.to) });
  }
  return blocks;
}

// Whether a line holds no text and lies in no block (between top-level
// blocks, or before or after them all).
function looseBlankLine(tree, line) {
  // A code, HTML or comment block's own blank line (an unclosed fence's last).
  if (blankLine(tree, line).literal) return false;
  for (let node = tree.topNode.firstChild; node && node.from < line.from; node = node.nextSibling) {
    // A block reaching past the line's start holds it (a list, a quote).
    if (node.to > line.from) return false;
  }
  return true;
}

// WP03A-F1: CodeMirror reads raw HTML blocks (`<div>`, `<!-- -->`, `<?`)
// that CreatorCrate's renderer, with raw HTML off, reads as paragraph text: a
// fence or list marker inside such a block opens there, a blank line inside it
// ends a paragraph, and the block never interrupts the paragraph above it. So
// from the first such block (at any depth) the parse no longer tells where the
// renderer's blocks begin and end, nor does the block just before it when no
// blank line separates the two. The earliest position this ambiguity reaches:
// a rule may go at or before it, never after it (Infinity when there is none).
const HTML_LIKE_BLOCK = /^(?:HTMLBlock|CommentBlock|ProcessingInstructionBlock)$/;

function htmlAmbiguityStart(state, tree) {
  let found = null;
  tree.iterate({
    enter(node) {
      if (found) return false;
      if (HTML_LIKE_BLOCK.test(node.name)) {
        found = node.node;
        return false;
      }
      return undefined;
    },
  });
  if (!found) return Infinity;
  let block = found;
  while (block.parent && block.parent.parent) block = block.parent;
  const previous = block.prevSibling;
  if (previous) {
    const lastLine = state.doc.lineAt(Math.max(previous.from, previous.to - 1));
    // Directly above, with no blank line between: the two may be one block.
    if (lastLine.number + 1 >= state.doc.lineAt(block.from).number) return previous.from;
  }
  return block.from;
}

export function insertHorizontalRule(view) {
  const { state } = view;
  const tree = parsedTree(state);
  if (!tree) return refuseBlock(view);
  if (state.selection.ranges.length > 1) return refuseBlock(view);
  const { main } = state.selection;
  let line = state.doc.lineAt(main.to);
  // A selection that ends at a line's start does not take that line.
  if (!main.empty && main.to === line.from && line.number > state.doc.lineAt(main.from).number) {
    line = state.doc.line(line.number - 1);
  }
  const textBefore = (number) => number >= 1 && state.doc.line(number).text.trim() !== '';
  const textAfter = (number) => number <= state.doc.lines && state.doc.line(number).text.trim() !== '';
  let at;
  let insert;
  let ruleTo;
  if (line.text.trim() === '') {
    if (!looseBlankLine(tree, line)) return refuseBlock(view);
    // The rule starts the line; any spaces the line held stay after it.
    const before = textBefore(line.number - 1) ? '\n' : '';
    const after = textAfter(line.number + 1) ? '\n' : '';
    at = line.from;
    insert = `${before}${HORIZONTAL_RULE}${after}`;
    ruleTo = at + before.length + HORIZONTAL_RULE.length;
  } else {
    let block = tree.resolve(line.from + line.text.search(/\S/), 1);
    while (block.parent && block.parent.parent) block = block.parent;
    if (!block.parent || !RULE_AFTER_BLOCKS.test(block.name)) return refuseBlock(view);
    const last = state.doc.lineAt(Math.max(block.from, block.to - 1));
    if (last.number === state.doc.lines) {
      at = last.to;
      insert = `\n\n${HORIZONTAL_RULE}`;
      ruleTo = at + 2 + HORIZONTAL_RULE.length;
    } else {
      // At the start of the line after the block, so a selection ending
      // there keeps exactly its text.
      at = last.to + 1;
      insert = `\n${HORIZONTAL_RULE}\n${textAfter(last.number + 1) ? '\n' : ''}`;
      ruleTo = at + 1 + HORIZONTAL_RULE.length;
    }
  }
  // Never inside a selection: it keeps its text (and the rule its own line).
  if (at > main.from && at < main.to) return refuseBlock(view);
  // Never where raw HTML makes the renderer's blocks uncertain (WP03A-F1).
  if (at > htmlAmbiguityStart(state, tree)) return refuseBlock(view);
  const changes = state.changes({ from: at, insert });
  const next = state.update({ changes }).state;
  const nextTree = parsedTree(next);
  if (!nextTree) return refuseBlock(view);
  // The rule reads as a top-level rule, and every other block is as it was.
  const ruleFrom = ruleTo - HORIZONTAL_RULE.length;
  const beforeBlocks = topLevelBlocks(state, tree);
  const afterBlocks = topLevelBlocks(next, nextTree);
  const rule = afterBlocks.findIndex((block) => block.from === ruleFrom);
  if (rule < 0 || afterBlocks[rule].name !== 'HorizontalRule' || afterBlocks[rule].text.trim() !== HORIZONTAL_RULE) {
    return refuseBlock(view);
  }
  afterBlocks.splice(rule, 1);
  if (afterBlocks.length !== beforeBlocks.length
    || afterBlocks.some((block, index) => block.name !== beforeBlocks[index].name
      || block.text !== beforeBlocks[index].text
      || block.from !== changes.mapPos(beforeBlocks[index].from, 1))) {
    return refuseBlock(view);
  }
  // A caret on the blank line follows the rule; any other selection keeps its
  // text, direction and place.
  const selection = main.empty && line.text.trim() === ''
    ? EditorSelection.cursor(ruleTo)
    : state.selection.map(changes, -1);
  return dispatchFormat(view, { changes, selection });
}

// ── Tables (WP01; structure WP03B-2) ──
//
// Sizes count columns and data rows: the rows below the header and its
// delimiter row. A table is made with, or grows to, at most these; an
// existing larger table is still read, and may shrink, but is never cut down.
export const TABLE_LIMITS = { columns: 10, rows: 20 };

// A size as typed: a whole number from 1 to `max`, or null for anything else
// (empty, fractional, negative, exponent or too large). Never clamped.
export function tableDimension(value, max) {
  let text = '';
  if (typeof value === 'number') text = String(value);
  else if (typeof value === 'string') text = value.trim();
  if (!/^\d+$/.test(text)) return null;
  const number = Number(text);
  return number >= 1 && number <= max ? number : null;
}

const TABLE_COMPLEX = 'This table is too complex to change safely; edit its Markdown directly.';
const TABLE_NOT_READ = 'The table could not be read yet. Try again in a moment.';
const TABLE_NO_TABLE = 'Place the cursor in a table to change its rows or columns.';
const TABLE_ONE_CURSOR = 'Table rows and columns change with one cursor only.';
const TABLE_ONE_CELL = 'Place the cursor, or a selection, within one cell of the table.';
const TABLE_INSERT_REFUSED = 'A table goes on a blank line or after a paragraph, heading, rule or table; not inside a list, quote, code or raw HTML.';
const TABLE_SIZE_INVALID = `Choose 1–${TABLE_LIMITS.columns} columns and 1–${TABLE_LIMITS.rows} rows.`;
const TABLE_ROW_LIMIT = `A table can have at most ${TABLE_LIMITS.rows} data rows here.`;
const TABLE_COLUMN_LIMIT = `A table can have at most ${TABLE_LIMITS.columns} columns here.`;
const TABLE_ABOVE_HEADER = 'Rows go below the header and its delimiter row; choose Insert row below.';
const TABLE_DELETE_HEADER = 'The header and delimiter rows stay; only data rows can be deleted.';
const TABLE_LAST_COLUMN = 'A table keeps at least one column; its last column cannot be deleted.';
const TABLE_MENU_STALE = 'The note or cursor changed since Edit table opened; open it again.';

// After one of these whole blocks, a table never splits anything (WP03B-2;
// WP03B-2-F1: a paragraph too, never only the caret's line of it).
const TABLE_AFTER_BLOCKS = /^(?:Paragraph|ATXHeading[1-6]|SetextHeading[12]|HorizontalRule|Table)$/;

// A Markdown table on lines of its own: a header row, the delimiter row and
// `rows` empty data rows. The first header cell is selected to type over.
// On a blank line between blocks it takes that line; in a paragraph,
// heading, rule or table it goes after the whole block. In a list, quote, code, HTML or any other block, with several
// selections, after raw HTML that leaves the renderer's blocks uncertain
// (WP03A-F1), or with an invalid size, nothing changes: { ok: false, reason }.
// The result is checked against the parse: the new lines read as exactly the
// table asked for, and every other block keeps its kind and source.
export function insertTable(view, columns, rows) {
  const { state } = view;
  const refuse = (reason) => {
    view.focus();
    return { ok: false, reason };
  };
  const columnCount = tableDimension(columns, TABLE_LIMITS.columns);
  const rowCount = tableDimension(rows, TABLE_LIMITS.rows);
  if (columnCount === null || rowCount === null) return refuse(TABLE_SIZE_INVALID);
  const tree = parsedTree(state);
  if (!tree) return refuse(TABLE_NOT_READ);
  if (state.selection.ranges.length > 1) return refuse(TABLE_ONE_CURSOR);
  const headers = Array.from({ length: columnCount }, (_, index) => `Column ${index + 1}`);
  const row = (cells) => `| ${cells.join(' | ')} |`;
  const table = [
    row(headers),
    row(headers.map((header) => '-'.repeat(header.length))),
    ...Array.from({ length: rowCount }, () => row(headers.map((header) => ' '.repeat(header.length)))),
  ].join('\n');
  const { doc } = state;
  const line = doc.lineAt(state.selection.main.head);
  const blocks = topLevelBlocks(state, tree);
  let from;
  let to;
  let before;
  let last;
  if (line.text.trim() === '') {
    if (!looseBlankLine(tree, line)) return refuse(TABLE_INSERT_REFUSED);
    from = line.from;
    to = line.to;
    before = line.number > 1 && doc.line(line.number - 1).text.trim() !== '' ? '\n' : '';
    last = line;
  } else {
    let block = tree.resolve(line.from + line.text.search(/\S/), 1);
    while (block.parent && block.parent.parent) block = block.parent;
    if (!block.parent || !TABLE_AFTER_BLOCKS.test(block.name)) return refuse(TABLE_INSERT_REFUSED);
    // After the whole block: a paragraph's every line (its soft and hard
    // breaks, its inline spans) stays one paragraph (WP03B-2-F1).
    last = doc.lineAt(Math.max(block.from, block.to - 1));
    from = last.to;
    to = last.to;
    before = '\n\n';
  }
  if (from > htmlAmbiguityStart(state, tree)) return refuse(TABLE_INSERT_REFUSED);
  const next = last.number < doc.lines ? doc.line(last.number + 1) : null;
  const after = next && next.text.trim() !== '' ? '\n' : '';
  const changes = state.changes({ from, to, insert: `${before}${table}${after}` });
  const nextState = state.update({ changes }).state;
  const nextTree = parsedTree(nextState);
  if (!nextTree) return refuse(TABLE_NOT_READ);
  // The blocks expected: the old ones, each whole, with its own source and
  // place, and the table among them. A block split in two never matches.
  const tableFrom = from + before.length;
  const shape = (name, text, at) => ({ name, text: text.trimEnd(), at });
  const expected = [];
  let placed = false;
  for (const block of blocks) {
    if (!placed && block.from >= to) {
      expected.push(shape('Table', table, tableFrom));
      placed = true;
    }
    expected.push(shape(block.name, block.text, changes.mapPos(block.from, 1)));
  }
  if (!placed) expected.push(shape('Table', table, tableFrom));
  const actual = topLevelBlocks(nextState, nextTree).map((block) => shape(block.name, block.text, block.from));
  if (actual.length !== expected.length
    || actual.some((block, index) => block.name !== expected[index].name || block.text !== expected[index].text
      || block.at !== expected[index].at)) {
    return refuse(TABLE_INSERT_REFUSED);
  }
  // Read as the renderer reads it: the size asked for, nothing more.
  let node = null;
  for (let each = nextTree.topNode.firstChild; each; each = each.nextSibling) {
    if (each.name === 'Table' && each.from === tableFrom) node = each;
  }
  const read = readTable(nextState, nextTree, node);
  if (!read.ok || read.table.columns !== columnCount || read.table.bodyCount !== rowCount) {
    return refuse(TABLE_INSERT_REFUSED);
  }
  const start = tableFrom + 2;
  dispatchFormat(view, { changes, selection: EditorSelection.range(start, start + headers[0].length) });
  return { ok: true };
}

// ── Reading a table as CreatorCrate's renderer does ──
//
// Rows and cells come from Markdown's parse (its Table, TableHeader,
// TableDelimiter and TableRow nodes and each row's cell-separating pipes),
// never from splitting lines at every `|`. That reading is then held to the
// renderer's own table rule (markdown-it's), and any table the two could
// read apart is refused whole:
// - A row's separating pipes must be exactly the renderer's: a pipe after a
//   backslash is literal to it (even after `\\`), and code spans do not hide
//   pipes from either.
// - The delimiter row passes the renderer's own check, with as many cells as
//   the header; the header and delimiter rows share their outer pipes.
// - No data row has more cells than the header (the renderer drops those);
//   fewer is fine (it shows empty cells).
// - Only a top-level table, no line indented past three spaces or by a tab,
//   no data row the renderer would read as a list, quote, heading, fence or
//   rule, and nothing directly before or after it but a block both read as
//   ending there.
// - Nothing after raw HTML that leaves the renderer's blocks uncertain (WP03A-F1).
const TABLE_BEFORE_BLOCKS = /^(?:Paragraph|ATXHeading[1-6]|HorizontalRule|FencedCode)$/;
const TABLE_END_BLOCKS = /^(?:Blockquote|BulletList|OrderedList|ATXHeading[1-6]|FencedCode|HorizontalRule)$/;
const RENDERER_BLOCK_START = /^(?:[-+*](?:[ \t]|$)|\d{1,9}[.)](?:[ \t]|$)|>|#{1,6}(?:[ \t]|$)|`{3,}|~{3,}|(?:-[ \t]*){3,}$|(?:\*[ \t]*){3,}$|(?:_[ \t]*){3,}$)/;

// The pipes the renderer splits a row at: any not right after a backslash.
function rendererPipes(text, offset) {
  const pipes = [];
  let escaped = false;
  for (let index = 0; index < text.length; index += 1) {
    const char = text[index];
    if (char === '|' && !escaped) pipes.push(offset + index);
    escaped = char === '\\';
  }
  return pipes;
}

// The renderer's delimiter row check: its cell count, or null if it is not one.
function rendererDelimiterCells(text) {
  const space = (char) => char === ' ' || char === '\t';
  if (text.length < 2 || !'|-:'.includes(text[0])) return null;
  if (!'|-:'.includes(text[1]) && !space(text[1])) return null;
  if (text[0] === '-' && space(text[1])) return null;
  if (/[^|\-: \t]/.test(text.slice(2))) return null;
  const parts = text.split('|');
  let count = 0;
  for (let index = 0; index < parts.length; index += 1) {
    const part = parts[index].trim();
    if (!part) {
      if (index === 0 || index === parts.length - 1) continue;
      return null;
    }
    if (!/^:?-+:?$/.test(part)) return null;
    count += 1;
  }
  return count;
}

// A row's cells between its pipes; a pipe that starts or ends the row is an
// outer pipe, with no cell beyond it.
function tableRowCells(from, to, pipes) {
  const bounds = [from - 1, ...pipes, to];
  const cells = [];
  for (let index = 0; index + 1 < bounds.length; index += 1) {
    cells.push({ from: bounds[index] + 1, to: bounds[index + 1] });
  }
  const lead = pipes.length > 0 && pipes[0] === from;
  const trail = pipes.length > 0 && pipes[pipes.length - 1] === to - 1;
  if (lead) cells.shift();
  if (trail && cells.length) cells.pop();
  return { lead, trail, cells };
}

// { ok: true, table } with each row's kind ('header', 'delimiter', 'body'),
// line, content span, outer pipes and cells (source spans between pipes), or
// { ok: false, reason } for a table it cannot read reliably.
function readTable(state, tree, node) {
  const fail = { ok: false, reason: TABLE_COMPLEX };
  if (!node || node.name !== 'Table' || !node.parent || node.parent.parent) return fail;
  const { doc } = state;
  const first = doc.lineAt(node.from);
  let last = doc.lineAt(node.to);
  if (last.from === node.to && last.number > first.number) last = doc.line(last.number - 1);
  const parts = [];
  for (let child = node.firstChild; child; child = child.nextSibling) parts.push(child);
  if (parts.length < 2 || parts.length !== last.number - first.number + 1) return fail;
  const rows = [];
  for (let index = 0; index < parts.length; index += 1) {
    const part = parts[index];
    const line = doc.line(first.number + index);
    const kind = index === 0 ? 'header' : index === 1 ? 'delimiter' : 'body';
    const name = { header: 'TableHeader', delimiter: 'TableDelimiter', body: 'TableRow' }[kind];
    if (part.name !== name || doc.lineAt(part.from).number !== line.number) return fail;
    const indent = /^[ \t]*/.exec(line.text)[0];
    if (indent.includes('\t') || indent.length > 3) return fail;
    const content = line.text.slice(indent.length).trimEnd();
    if (!content) return fail;
    const contentFrom = line.from + indent.length;
    const contentTo = contentFrom + content.length;
    let pipes;
    if (kind === 'delimiter') {
      pipes = [];
      for (let at = content.indexOf('|'); at >= 0; at = content.indexOf('|', at + 1)) pipes.push(contentFrom + at);
      const count = rendererDelimiterCells(line.text.slice(indent.length));
      if (count === null || !pipes.length) return fail;
      rows.push({ kind, line, contentFrom, contentTo, ...tableRowCells(contentFrom, contentTo, pipes), aligns: count });
      continue;
    }
    pipes = rendererPipes(content, contentFrom);
    const parsed = [];
    for (let child = part.firstChild; child; child = child.nextSibling) {
      if (child.name === 'TableDelimiter') parsed.push(child.from);
    }
    if (parsed.length !== pipes.length || parsed.some((at, each) => at !== pipes[each])) return fail;
    if (kind === 'header' && !pipes.length) return fail;
    if (kind === 'body' && RENDERER_BLOCK_START.test(content)) return fail;
    rows.push({ kind, line, contentFrom, contentTo, ...tableRowCells(contentFrom, contentTo, pipes) });
  }
  const [header, delimiter] = rows;
  const columns = header.cells.length;
  if (!columns || delimiter.aligns !== columns || delimiter.cells.length !== columns
    || header.lead !== delimiter.lead || header.trail !== delimiter.trail
    || rows.some((row) => row.cells.length > columns)) return fail;
  // Bounded as the renderer bounds it.
  if (first.number > 1 && doc.line(first.number - 1).text.trim() !== '') {
    const previous = node.prevSibling;
    if (!previous || !TABLE_BEFORE_BLOCKS.test(previous.name)
      || doc.lineAt(Math.max(previous.from, previous.to - 1)).number !== first.number - 1) return fail;
  }
  if (last.number < doc.lines && doc.line(last.number + 1).text.trim() !== '') {
    const following = node.nextSibling;
    if (!following || !TABLE_END_BLOCKS.test(following.name)
      || doc.lineAt(following.from).number !== last.number + 1) return fail;
  }
  if (htmlAmbiguityStart(state, tree) <= node.to) return fail;
  return { ok: true, table: { from: node.from, to: node.to, rows, columns, bodyCount: rows.length - 2 } };
}

function tableNodeAround(tree, pos) {
  for (const side of [-1, 1]) {
    for (let node = tree.resolveInner(pos, side); node; node = node.parent) {
      if (node.name === 'Table') return node;
    }
  }
  return null;
}

// The table a position is in. The parse starts a table at its header row's
// first non-space character, so a position in that row's indentation (up to
// three spaces) is in the table too, as one in a delimiter or data row's
// indentation already is (WP03B-2-F1): its row's first column. Bounded by the
// line, so nothing before the header row (a paragraph, a blank line, another
// table) is ever taken as in it. The toolbar's Edit table trigger and every
// table edit read this one rule.
function tableNodeAt(state, tree, pos) {
  const node = tableNodeAround(tree, pos);
  if (node) return node;
  const line = state.doc.lineAt(pos);
  const indent = /^ {0,3}/.exec(line.text)[0].length;
  if (pos - line.from >= indent) return null;
  const header = tableNodeAround(tree, line.from + indent);
  return header && header.from === line.from + indent ? header : null;
}

// The cell a position is in: before a pipe, the cell that pipe ends; after
// it, the cell it starts. Before a row's first cell (its indentation or
// leading pipe) is the first cell; past its last (a trailing pipe, or the end
// of a short row) is its last.
function tableCellIndex(row, pos) {
  for (let index = 0; index < row.cells.length; index += 1) {
    if (pos <= row.cells[index].to) return index;
  }
  return Math.max(0, row.cells.length - 1);
}

// The place to type in a row's cell: at its text, or one space into an empty cell.
function tableCellCaret(state, row, column) {
  if (!row.cells.length) return row.contentTo;
  const cell = row.cells[Math.min(column, row.cells.length - 1)];
  const start = state.sliceDoc(cell.from, cell.to).search(/\S/);
  return start >= 0 ? cell.from + start : Math.min(cell.from + 1, cell.to);
}

// The table, row and column the selection is in: one caret, or one selection
// within a single cell, in a table read reliably. Anything else is refused.
function tableTarget(state) {
  const tree = parsedTree(state);
  if (!tree) return { ok: false, reason: TABLE_NOT_READ };
  if (state.selection.ranges.length > 1) return { ok: false, reason: TABLE_ONE_CURSOR };
  const { main } = state.selection;
  const node = tableNodeAt(state, tree, main.head);
  if (!node) return { ok: false, reason: TABLE_NO_TABLE };
  const read = readTable(state, tree, node);
  if (!read.ok) return read;
  const { table } = read;
  const rowAt = (pos) => table.rows.findIndex((row) => row.line.number === state.doc.lineAt(pos).number);
  const rowIndex = rowAt(main.head);
  if (rowIndex < 0) return { ok: false, reason: TABLE_COMPLEX };
  const column = tableCellIndex(table.rows[rowIndex], main.head);
  if (!main.empty && (rowAt(main.anchor) !== rowIndex || tableCellIndex(table.rows[rowIndex], main.anchor) !== column)) {
    return { ok: false, reason: TABLE_ONE_CELL };
  }
  return { ok: true, tree, table, rowIndex, column };
}

// Each row's kind and exact cell source, for checking an edit's result.
const NEW_CELL = Symbol('new cell');
function tableModel(state, table) {
  return table.rows.map((row) => ({ kind: row.kind, cells: row.cells.map((cell) => state.sliceDoc(cell.from, cell.to)) }));
}
function tableModelMatches(actual, expected) {
  return actual.length === expected.length && actual.every((row, index) => {
    const want = expected[index];
    // A new data row: empty cells, as many as the header or fewer (a row
    // without a trailing pipe ends on a cell the renderer reads as empty).
    if (want.blank) return row.kind === 'body' && row.cells.length <= want.blank && row.cells.every((cell) => /^\s*$/.test(cell));
    return row.kind === want.kind && row.cells.length === want.cells.length
      && row.cells.every((cell, each) => (want.cells[each] === NEW_CELL
        ? (row.kind === 'delimiter' ? /^\s*-+\s*$/ : /^\s*$/).test(cell)
        : cell === want.cells[each]));
  });
}

// An edit's result, checked before it is made: the same table, read as
// reliably, holding exactly the cells expected (every unchanged cell's source
// exact), every other block with its kind, source and place. Then one
// transaction, with the caret `caret(table, state)` gives in the new table.
function planTableChange(state, target, changeSpec, expected, caret) {
  const changes = state.changes(changeSpec);
  const next = state.update({ changes }).state;
  const nextTree = parsedTree(next);
  if (!nextTree) return { ok: false, reason: TABLE_NOT_READ };
  const from = changes.mapPos(target.table.from, -1);
  let node = null;
  for (let each = nextTree.topNode.firstChild; each; each = each.nextSibling) {
    if (each.name === 'Table' && each.from === from) node = each;
  }
  const read = readTable(next, nextTree, node);
  if (!read.ok || !tableModelMatches(tableModel(next, read.table), expected)) return { ok: false, reason: TABLE_COMPLEX };
  const before = topLevelBlocks(state, target.tree).filter((block) => block.from !== target.table.from);
  const after = topLevelBlocks(next, nextTree).filter((block) => block.from !== from);
  if (before.length !== after.length || after.some((block, index) => block.name !== before[index].name
    || block.text !== before[index].text || block.from !== changes.mapPos(before[index].from, 1))) {
    return { ok: false, reason: TABLE_COMPLEX };
  }
  return { ok: true, spec: { changes, selection: EditorSelection.cursor(caret(read.table, next)) } };
}

// An empty data row in the header's style: its indentation and outer pipes,
// cells as wide as a framed table's. Without a leading pipe the first cell is
// one space, unless that would indent the row four columns, which ends the
// table and starts indented code (WP01-F5, F2-D). `caret`: where its first
// cell is typed in, from the line's start.
function blankTableRow(state, table) {
  const header = table.rows[0];
  const indent = state.sliceDoc(header.line.from, header.contentFrom);
  const firstCell = !header.lead && indent.length >= 3 ? '' : ' ';
  const blank = Array.from({ length: table.columns }, (_, column) => {
    if (column === 0 && !header.lead) return firstCell;
    return column === table.columns - 1 && !header.trail ? ' ' : '   ';
  });
  return {
    text: `${indent}${header.lead ? '|' : ''}${blank.join('|')}${header.trail ? '|' : ''}`,
    caret: indent.length + (header.lead ? 2 : firstCell.length),
  };
}

// Insert row above or below: an empty data row next to the caret's data row.
// From the header or delimiter row, below means first in the body (as WP01's
// Add Row); above them is no data row's place, so it is refused.
function planInsertRow(state, target, where) {
  const { table, rowIndex } = target;
  const row = table.rows[rowIndex];
  if (where === 'above' && row.kind !== 'body') return { ok: false, reason: TABLE_ABOVE_HEADER };
  if (table.bodyCount >= TABLE_LIMITS.rows) return { ok: false, reason: TABLE_ROW_LIMIT };
  const { text: blank, caret } = blankTableRow(state, table);
  let changes;
  let index;
  if (where === 'below') {
    const at = row.kind === 'body' ? row.line : table.rows[1].line;
    changes = { from: at.to, insert: `\n${blank}` };
    index = row.kind === 'body' ? rowIndex + 1 : 2;
  } else {
    changes = { from: row.line.from, insert: `${blank}\n` };
    index = rowIndex;
  }
  const expected = tableModel(state, table);
  expected.splice(index, 0, { kind: 'body', blank: table.columns });
  return planTableChange(state, target, changes, expected, (next) => next.rows[index].line.from + caret);
}

// Delete row: the caret's data row, whole. The header and delimiter rows are
// never deleted. The last data row may go: a header and delimiter alone are
// still a table (to the parse and to CreatorCrate's renderer). The caret goes
// to the same column of the row after, else the row before, else the header.
function planDeleteRow(state, target) {
  const { table, rowIndex, column } = target;
  const row = table.rows[rowIndex];
  if (row.kind !== 'body') return { ok: false, reason: TABLE_DELETE_HEADER };
  const { line } = row;
  const changes = line.number < state.doc.lines
    ? { from: line.from, to: line.to + 1 }
    : { from: line.from - 1, to: line.to };
  const expected = tableModel(state, table);
  expected.splice(rowIndex, 1);
  return planTableChange(state, target, changes, expected, (next, nextState) => {
    const index = rowIndex < next.rows.length ? rowIndex : next.rows.length > 2 ? next.rows.length - 1 : 0;
    return tableCellCaret(nextState, next.rows[index], column);
  });
}

// Insert column left or right of the caret's column: an empty header cell,
// a `---` delimiter cell (no alignment; the other columns keep theirs) and
// an empty cell in every row that reaches it. A shorter row that ends before
// the new column already reads as empty there and is left as it is. A row
// without a leading pipe gains one to hold a new first cell; one without a
// trailing pipe gains one to hold a new last cell (each such row's outer cell
// then gains the one space beside it).
function planInsertColumn(state, target, side) {
  const { table, rowIndex, column } = target;
  if (table.columns >= TABLE_LIMITS.columns) return { ok: false, reason: TABLE_COLUMN_LIMIT };
  const at = side === 'left' ? column : column + 1;
  const expected = tableModel(state, table);
  const changes = [];
  const touched = new Set();
  table.rows.forEach((row, index) => {
    const count = row.cells.length;
    const cell = row.kind === 'delimiter' ? ' --- ' : '   ';
    const cells = expected[index].cells;
    if (at < count) {
      if (at > 0 || row.lead) {
        changes.push({ from: row.cells[at].from, insert: `${cell}|` });
      } else {
        changes.push({ from: row.contentFrom, insert: `|${cell}| ` });
        cells[0] = ` ${cells[0]}`;
      }
    } else if (at === count && count === table.columns) {
      if (row.trail) {
        changes.push({ from: row.contentTo, insert: `${cell}|` });
      } else {
        changes.push({ from: row.contentTo, insert: ` |${cell}|` });
        cells[count - 1] = `${cells[count - 1]} `;
      }
    } else {
      return;
    }
    cells.splice(at, 0, NEW_CELL);
    touched.add(index);
  });
  return planTableChange(state, target, changes, expected, (next, nextState) => {
    const index = rowIndex !== 1 && touched.has(rowIndex) ? rowIndex : 0;
    return tableCellCaret(nextState, next.rows[index], at);
  });
}

// Delete column: the caret's column from every row that reaches it, with its
// delimiter cell; every other cell keeps its source and alignment. The last
// remaining column is never deleted (no table without one), and a row whose
// only cell has no pipe to keep it a row is refused with the whole edit.
// WP03B-2-F1: from two columns to one, a row without outer pipes (`A | B`)
// gains both around the cell it keeps (`| B|`, `|A |`), that cell's source
// exact, so the row stays a table row. So does one with only a leading pipe
// (`| A | B`): one cell after a leading pipe alone is no table to the parse,
// though it is to the renderer. A trailing pipe alone (`B |`) already holds it,
// unless a cell it keeps is empty (WP03B-2-F2): `   |` alone is no row, so
// then every such row gains the leading pipe too (`|   |`, `| ---: |`,
// `| y |`), each kept cell's source exact.
function planDeleteColumn(state, target) {
  const { table, rowIndex, column } = target;
  if (table.columns <= 1) return { ok: false, reason: TABLE_LAST_COLUMN };
  const expected = tableModel(state, table);
  const changes = [];
  const trailOnly = (row) => table.columns === 2 && row.cells.length === 2 && !row.lead && row.trail;
  const frameTrailOnly = table.rows.some((row) => {
    if (!trailOnly(row)) return false;
    const kept = row.cells[1 - column];
    return state.sliceDoc(kept.from, kept.to).trim() === '';
  });
  for (const [index, row] of table.rows.entries()) {
    const count = row.cells.length;
    if (column >= count) continue;
    const cell = row.cells[column];
    const cells = expected[index].cells;
    if (count === 1) {
      if (!row.lead && !row.trail) return { ok: false, reason: TABLE_COMPLEX };
      const keep = row.lead && row.trail ? ' ' : '';
      changes.push({ from: cell.from, to: cell.to, insert: keep });
      expected[index].cells = keep ? [keep] : [];
      continue;
    }
    if (count === 2 && table.columns === 2 && (!row.trail || (frameTrailOnly && trailOnly(row)))) {
      const kept = row.cells[1 - column];
      changes.push({ from: row.contentFrom, to: row.contentTo, insert: `|${state.sliceDoc(kept.from, kept.to)}|` });
      cells.splice(column, 1);
      continue;
    }
    // The cell with the pipe after it, or a last cell without one with the
    // pipe before it (and the spaces before that pipe, which would be left
    // trailing the row: the renderer never reads them either).
    if (column === 0 && !row.lead) {
      // A first cell without a leading pipe: with the pipe after it and the
      // spaces after that, so the row keeps its indentation.
      const following = cells[1];
      const kept = following.trimStart();
      changes.push({ from: cell.from, to: cell.to + 1 + (following.length - kept.length) });
      cells[1] = kept;
    } else if (column < count - 1 || row.trail) {
      changes.push({ from: cell.from, to: cell.to + 1 });
    } else {
      const previous = cells[column - 1];
      const kept = previous.trimEnd();
      changes.push({ from: cell.from - 1 - (previous.length - kept.length), to: cell.to });
      cells[column - 1] = kept;
    }
    cells.splice(column, 1);
  }
  return planTableChange(state, target, changes, expected, (next, nextState) => {
    const at = Math.min(column, next.columns - 1);
    const row = next.rows[rowIndex];
    const index = rowIndex !== 1 && row && row.cells.length > at ? rowIndex : 0;
    return tableCellCaret(nextState, next.rows[index], at);
  });
}

const TABLE_PLANS = {
  rowAbove: (state, target) => planInsertRow(state, target, 'above'),
  rowBelow: (state, target) => planInsertRow(state, target, 'below'),
  deleteRow: planDeleteRow,
  columnLeft: (state, target) => planInsertColumn(state, target, 'left'),
  columnRight: (state, target) => planInsertColumn(state, target, 'right'),
  deleteColumn: planDeleteColumn,
};
export const TABLE_EDITS = Object.keys(TABLE_PLANS);

// What each table edit would do from the current selection, computed (and
// checked) without changing anything: { ok, reason, edits: { [edit]: true |
// reason } }. `ok` is false, with every edit refused, when there is no table
// at the selection or it cannot be read reliably.
export function tableEditStates(state) {
  const target = tableTarget(state);
  const edits = {};
  for (const edit of TABLE_EDITS) {
    if (!target.ok) {
      edits[edit] = target.reason;
      continue;
    }
    const plan = TABLE_PLANS[edit](state, target);
    edits[edit] = plan.ok ? true : plan.reason;
  }
  const at = target.ok ? { from: target.table.from, rowIndex: target.rowIndex, column: target.column } : null;
  return { ok: target.ok, reason: target.ok ? null : target.reason, edits, target: at };
}

// One table edit: { ok: true } as one Undo step, or { ok: false, reason }
// with the source, selection and history exactly as they were. `expected`
// (WP03B-2-F1), from tableEditStates: the edit applies only to that very
// table, row and column, never to another the selection is in now.
export function editTable(view, edit, expected = null) {
  const { state } = view;
  const target = tableTarget(state);
  if (expected && (!target.ok || target.table.from !== expected.from
    || target.rowIndex !== expected.rowIndex || target.column !== expected.column)) {
    view.focus();
    return { ok: false, reason: TABLE_MENU_STALE };
  }
  const plan = target.ok ? TABLE_PLANS[edit](state, target) : target;
  if (!plan.ok) {
    view.focus();
    return { ok: false, reason: plan.reason };
  }
  dispatchFormat(view, plan.spec);
  return { ok: true };
}

export const insertTableRow = (view, where = 'below') => editTable(view, where === 'above' ? 'rowAbove' : 'rowBelow');
export const deleteTableRow = (view) => editTable(view, 'deleteRow');
export const insertTableColumn = (view, side = 'right') => editTable(view, side === 'left' ? 'columnLeft' : 'columnRight');
export const deleteTableColumn = (view) => editTable(view, 'deleteColumn');
// WP01's Add Row is Insert row below (WP03B-2): the same row, place, style
// and caret, now for any table read reliably (escaped pipes and code spans
// included) and within the row limit.
export const addTableRow = (view) => insertTableRow(view, 'below');

// Whether the position is in a table at all (the Edit table menu's trigger
// is enabled there; its edits then read the table in full).
export function tableAt(state, pos = state.selection.main.head) {
  const tree = ensureSyntaxTree(state, Math.min(state.doc.length, pos + 1), 100) || syntaxTree(state);
  const node = tableNodeAt(state, tree, pos);
  if (!node) return null;
  const first = state.doc.lineAt(node.from);
  let last = state.doc.lineAt(node.to);
  if (last.from === node.to && last.number > first.number) last = state.doc.line(last.number - 1);
  const lines = [];
  for (let number = first.number; number <= last.number; number += 1) lines.push(state.doc.line(number));
  return { node, lines };
}

// ── Tab and Shift+Tab in a table: from cell to cell (WP03B-3) ──
//
// The cells Tab visits are the table's cells as tableTarget reads them (the
// parse's rows and pipes, held to the renderer's rule): every header and
// data-row cell with a place in the source, in document order. The delimiter
// row's cells are none of them, nor is a short row's missing trailing cell:
// it has no source to put the caret in, and Tab never writes one.
function tableNavigationCells(table) {
  const cells = [];
  table.rows.forEach((row, rowIndex) => {
    if (row.kind === 'delimiter') return;
    row.cells.forEach((_, column) => cells.push({ rowIndex, column }));
  });
  return cells;
}

// Where Tab (`direction` 1) or Shift+Tab (-1) goes from the selection, read
// without changing anything:
//   { kind: 'move', pos }      a caret in the next or previous cell, at its
//                              text (one space into an empty cell);
//   { kind: 'addRow', target } Tab from the last cell: Insert row below there;
//   null                       not a table move: no table read reliably here,
//                              several selections, a selection across cells,
//                              or Shift+Tab from the first header cell.
// A caret in the delimiter row is between the header and the data rows: Tab
// goes to the first data cell (in a header-only table, where Tab from the last
// header cell goes), Shift+Tab to the last header cell. One selection within a
// cell is left as a caret in the cell it goes to; nothing selected is replaced.
export function tableNavigationTarget(state, direction) {
  const target = tableTarget(state);
  if (!target.ok) return null;
  const { table, rowIndex, column } = target;
  const cells = tableNavigationCells(table);
  const move = (cell) => ({ kind: 'move', pos: tableCellCaret(state, table.rows[cell.rowIndex], cell.column) });
  if (table.rows[rowIndex].kind === 'delimiter') {
    const firstData = cells.findIndex((cell) => cell.rowIndex > 1);
    if (direction < 0) return move(cells[(firstData < 0 ? cells.length : firstData) - 1]);
    return firstData < 0 ? { kind: 'addRow', target } : move(cells[firstData]);
  }
  const index = cells.findIndex((cell) => cell.rowIndex === rowIndex && cell.column === column);
  if (index < 0) return null;
  const next = index + direction;
  if (next < 0) return null;
  if (next >= cells.length) return { kind: 'addRow', target };
  return move(cells[next]);
}

// One Tab or Shift+Tab in a table: { handled: true } once the caret has moved
// (a selection-only transaction: no source change, no Undo step) or, from the
// last cell, Insert row below has added one empty data row as its own Undo
// step, the caret in its first cell. { handled: false } where it is no table
// move, with `reason` when Insert row below refused (the row limit, or a
// table it cannot change safely): nothing changes then. `addRow: false`
// (a held key's repeat) moves the caret but never adds a row: { handled:
// true } with nothing changed.
export function navigateTableCell(view, direction, { addRow = true } = {}) {
  const plan = tableNavigationTarget(view.state, direction);
  if (!plan) return { handled: false };
  if (plan.kind === 'move') {
    view.dispatch({ selection: EditorSelection.cursor(plan.pos), scrollIntoView: true, userEvent: 'select' });
    return { handled: true };
  }
  if (!addRow) return { handled: true };
  const insert = TABLE_PLANS.rowBelow(view.state, plan.target);
  if (!insert.ok) return { handled: false, reason: insert.reason };
  dispatchFormat(view, insert.spec);
  return { handled: true, added: true };
}

// ── Tab and Shift+Tab in a fenced code block: indent and outdent (WP03B-3) ──
//
// Only the content lines of a top-level fenced block read reliably (its fence
// as the Code block menu reads it, before any raw HTML that leaves the
// renderer's blocks uncertain): never a fence line, never a block in a list
// or quote (whose markers start its lines), never indented code (whose
// indentation is what makes it code). Every selection's lines must lie within
// one such block's content, or nothing here applies.
function codeContentBlocks(state, tree) {
  const limit = htmlAmbiguityStart(state, tree);
  const blocks = [];
  for (let node = tree.topNode.firstChild; node; node = node.nextSibling) {
    if (node.name !== 'FencedCode' || node.to > limit || !fenceReading(state, node).safe) continue;
    const open = state.doc.lineAt(node.from).number;
    const close = node.lastChild && node.lastChild !== node.firstChild && node.lastChild.name === 'CodeMark'
      ? state.doc.lineAt(node.lastChild.from).number
      : null;
    // An unclosed fence runs to the end of the note, for both readers.
    const last = close === null ? state.doc.lineAt(node.to).number : close - 1;
    const fence = state.sliceDoc(node.firstChild.from, node.firstChild.to);
    if (last > open) blocks.push({ first: open + 1, last, marker: fence[0], length: fence.length });
  }
  return blocks;
}

function selectionInCode(state, tree) {
  const blocks = codeContentBlocks(state, tree);
  return blocks.length > 0 && state.selection.ranges.every((range) => {
    const { first, last } = codeLinesOf(state, range);
    return blocks.some((block) => first.number >= block.first && last.number <= block.last);
  });
}

// Indent (1) or outdent (-1) every selected code line, as CodeMirror's own
// indentMore and indentLess select lines (a selection ending at a line's
// start leaves that line). Indenting adds the editor's indentation unit at
// the line's start, or one tab before a line already indented by a tab, so
// a tab-indented line moves one tab stop and no tab becomes spaces. A blank
// line within a several-line selection is left as it is. Outdenting removes
// one leading tab, or up to one unit of leading spaces (never past a tab).
// Each selection keeps its direction and the primary stays primary. null
// where this does not apply; a spec whose changes may be empty (nothing to
// outdent) otherwise; { refused } where the changes would make a code line
// its block's closing fence, so none of them is made.
export function codeIndentChange(state, direction) {
  const tree = parsedTree(state);
  if (!tree || !selectionInCode(state, tree)) return null;
  const unit = state.facet(indentUnit);
  let doneLine = 0;
  const spec = state.changeByRange((range) => {
    const { first, last } = codeLinesOf(state, range);
    const several = first.number !== last.number;
    const changes = [];
    for (let number = Math.max(first.number, doneLine + 1); number <= last.number; number += 1) {
      const line = state.doc.line(number);
      const lead = /^[ \t]*/.exec(line.text)[0];
      if (direction > 0) {
        if (several && lead.length === line.length) continue;
        changes.push({ from: line.from, insert: lead[0] === '\t' ? '\t' : unit });
      } else if (lead) {
        const spaces = /^ */.exec(lead)[0].length;
        const remove = lead[0] === '\t' ? 1 : Math.min(spaces, unit === '\t' ? state.tabSize : unit.length);
        changes.push({ from: line.from, to: line.from + remove });
      }
    }
    doneLine = Math.max(doneLine, last.number);
    const set = state.changes(changes);
    return { changes: set, range: EditorSelection.range(set.mapPos(range.anchor, 1), set.mapPos(range.head, 1)) };
  });
  return closesCodeEarly(state, tree, spec.changes) ? { refused: CODE_FENCE_CLOSED_EARLY } : spec;
}

const CODE_FENCE_CLOSED_EARLY = 'Outdenting would make a code line close its block early, so nothing was outdented.';

// Whether a line closes a fenced block that `marker` opened `length` long, as
// the renderer (markdown-it) reads a top-level block's closing fence: less
// than four columns of leading spaces and tabs (a tab reaching the next stop
// of four), then the same marker at least as long, then only spaces and tabs.
function closesFence(text, marker, length) {
  const lead = /^[ \t]*/.exec(text)[0];
  let columns = 0;
  for (const ch of lead) columns += ch === '\t' ? 4 - (columns % 4) : 1;
  if (columns >= 4) return false;
  const run = /^(`+|~+)[ \t]*$/.exec(text.slice(lead.length));
  return Boolean(run) && run[1][0] === marker && run[1].length >= length;
}

// Whether changing code lines' indentation would turn one of them into its
// block's closing fence (ending the block there, so its later lines and the
// note after it read differently). Indentation never adds or removes a line,
// so each changed line keeps its number, and its block, in the result.
function closesCodeEarly(state, tree, changes) {
  if (changes.empty) return false;
  const blocks = codeContentBlocks(state, tree);
  const doc = changes.apply(state.doc);
  let unsafe = false;
  changes.iterChangedRanges((fromA) => {
    const number = state.doc.lineAt(fromA).number;
    const block = blocks.find(({ first, last }) => number >= first && number <= last);
    // A change outside every block's content is not one this reads: refuse.
    if (!block || closesFence(doc.line(number).text, block.marker, block.length)) unsafe = true;
  });
  return unsafe;
}

// One Tab or Shift+Tab in code: { handled: true } when lines were indented or
// outdented, as one Undo step of their own; { handled: false } where this
// does not apply or nothing could be outdented (nothing changes then), with
// a reason where outdenting would close the block early (nothing changes at
// all: no line of any selection is outdented).
export function indentCode(view, direction) {
  const spec = codeIndentChange(view.state, direction);
  if (spec?.refused) return { handled: false, reason: spec.refused };
  if (!spec || spec.changes.empty) return { handled: false };
  view.dispatch({
    ...spec,
    scrollIntoView: true,
    userEvent: direction > 0 ? 'input.indent' : 'delete.dedent',
    annotations: isolateHistory.of('full'),
  });
  return { handled: true };
}

// Enter in code (WP03B-3): CodeMirror's own Enter keeps a line's indentation
// as columns, writing it as spaces. On a code line indented with a tab, the
// new line instead starts with the same leading whitespace, exactly (only as
// much of it as lies before the caret): one caret, in a fenced block's content
// read reliably. Everywhere else, null: CodeMirror's Enter is kept.
export function codeNewlineChange(state) {
  const { ranges } = state.selection;
  if (ranges.length !== 1 || !ranges[0].empty) return null;
  const pos = ranges[0].head;
  const line = state.doc.lineAt(pos);
  const lead = /^[ \t]*/.exec(line.text)[0].slice(0, pos - line.from);
  if (!lead.includes('\t')) return null;
  const tree = parsedTree(state);
  if (!tree || !selectionInCode(state, tree)) return null;
  const insert = `${state.lineBreak}${lead}`;
  return { changes: { from: pos, insert }, selection: EditorSelection.cursor(pos + insert.length) };
}

// ── Markdown help: one description of each toolbar control ──
//
// The toolbar's styled tooltips (name and shortcut), its buttons' accessible
// descriptions and the Markdown help strip all read this one table. A
// shortcut is the key after the platform's modifier, as the keymap binds it.
// `example` is literal Markdown, always shown as text.
export const MARKDOWN_HELP_GENERAL = 'general';
export const MARKDOWN_HELP = {
  [MARKDOWN_HELP_GENERAL]: {
    name: 'Markdown basics',
    description: 'Formatting is written as plain characters around your text. Point to or focus a toolbar button, or choose a topic, to see its Markdown.',
    example: '**bold**  *italic*  ## Heading  - List item',
  },
  heading: {
    name: 'Heading',
    description: 'Make the current lines a section heading (levels 1–6). The menu marks the current level. With the cursor in a heading, choose another level to change it, or its own level or Paragraph to make it text again.',
    example: '## Chapter notes',
  },
  bold: {
    name: 'Bold',
    description: 'Emphasize the selected text. With the cursor or a selection in bold text, remove its bold.',
    example: '**text**',
    shortcut: 'B',
  },
  italic: {
    name: 'Italic',
    description: 'Italicize the selected text. With the cursor or a selection in italic text, remove its italics.',
    example: '*text*',
    shortcut: 'I',
  },
  strikethrough: {
    name: 'Strikethrough',
    description: 'Cross out text without deleting it. With the cursor or a selection in crossed-out text, remove it.',
    example: '~~text~~',
  },
  quote: {
    name: 'Quote',
    description: 'Format the selected lines as a quotation. With the cursor in a quotation, remove its > without selecting it.',
    example: '> Quoted text',
  },
  bullet: {
    name: 'Bullet list',
    description: 'Make the selected lines an unordered list. With the cursor in a bulleted item, remove its bullet.',
    example: '- List item',
  },
  ordered: {
    name: 'Numbered list',
    description: 'Make the selected lines an ordered list. With the cursor in a numbered item, remove its number.',
    example: '1. List item',
  },
  task: {
    name: 'Task list',
    description: 'Make the selected lines tasks; existing tasks stay open or completed. When every selected line is a task, the task markers are removed. In the source, [ ] is open and [x] is completed.',
    example: '- [ ] Task\n- [x] Task',
  },
  link: {
    name: 'Link',
    description: 'Select text to create a link and enter its destination. Select a URL to create a link and enter its display text. With the cursor in a link, select its destination to replace it.',
    example: '[Docs](https://example.com)',
    shortcut: 'K',
  },
  code: {
    name: 'Inline code',
    description: 'Format a short snippet as code. With the cursor or a selection in inline code, remove its backticks.',
    example: '`count`',
    shortcut: 'E',
  },
  codeBlock: {
    name: 'Code block',
    description: 'Put lines in a code block. In one, the menu marks its language; change only that, or pick Plain text for none.',
    example: '```js\nconst total = 1;\n```',
  },
  rule: {
    name: 'Horizontal rule',
    description: 'Insert a line between sections, after the current paragraph or heading or on the current blank line. Lists, quotes and code are left unchanged.',
    example: '---',
  },
  table: {
    name: 'Insert table',
    description: '1–10 columns, 1–20 data rows; on a blank line or after a paragraph, heading or table. In a table, use Edit table.',
    example: '| Name | Role |\n| ---- | ---- |\n| Ada  | Lead |',
  },
  tableEdit: {
    name: 'Edit table',
    description: 'With the cursor in a table: insert a row above or below its row, or delete that row; insert a column left or right of its column, or delete that column. The header and delimiter rows and the last column stay; other cells and alignments are kept. A table that could read differently when shown is left unchanged.',
    example: '| Name |   | Role |\n| ---- | --- | ---- |',
  },
  // WP03B-3: what Tab and Shift+Tab do in the source, and how to leave it.
  tabKey: {
    name: 'Tab key',
    description: `In a table, Tab and Shift+Tab go to the next or previous cell; Tab in the last cell adds a row. In a code block, they indent or outdent the selected lines. Elsewhere they leave the editor; ${IS_MAC ? 'Shift+Option+M' : 'Ctrl+M'} makes them leave from tables and code too.`,
  },
  undo: { name: 'Undo', description: 'Reverse the last edit.', shortcut: 'Z' },
  redo: { name: 'Redo', description: 'Reapply the last undone edit.', shortcut: IS_MAC ? 'Shift+Z' : 'Y' },
  // Navigation moves the cursor only: the note, its history and its unsaved
  // state stay as they are (WP03B-1).
  outline: {
    name: 'Go to heading',
    description: 'Move the cursor to one of the note’s headings, listed in order and indented by level. Nothing in the note changes.',
  },
  gotoLine: {
    name: 'Go to line',
    description: 'Move the cursor to a line by its number; 1 is the first line. Add :column for a place in the line, + or - for lines from here, or % for a share of the note. Escape closes it.',
    // CodeMirror's own Go to Line key (Mod-Alt-g).
    shortcut: IS_MAC ? '⌥G' : 'Alt+G',
    ariaShortcut: 'Alt+G',
  },
  search: { name: 'Find and replace', description: 'Find or replace text throughout the note.', shortcut: 'F' },
};

// ── Markdown help from the source: the topic of the syntax at a position ──
//
// Read from the Markdown parse CodeMirror already keeps (never reparsed here),
// walking out from the innermost node at one character, so the most specific
// construct wins: Inline code in a list item is Inline code, Bold in a quote is
// Bold. A fenced or indented code block, an HTML block and an image hold no
// formatting, so nothing inside them is read as any. Escaped marks (`\*`) are
// literal text: the parse gives them no emphasis, so they show no topic.
const HEADING_NODE = /^(?:ATX|Setext)Heading(\d)$/;
const LITERAL_BLOCKS = new Set(['CodeBlock', 'HTMLBlock', 'CommentBlock', 'ProcessingInstructionBlock', 'Image']);
const CONTEXT_NODES = {
  InlineCode: 'code',
  StrongEmphasis: 'bold',
  Emphasis: 'italic',
  Strikethrough: 'strikethrough',
  Link: 'link',
  Autolink: 'link',
  Task: 'task',
  Blockquote: 'quote',
  Table: 'table',
  HorizontalRule: 'rule',
};
const LIST_TOPICS = { BulletList: 'bullet', OrderedList: 'ordered' };
const DETAIL_LENGTH = 24;

// A fenced block's language, as its opening fence's info string names it.
function codeBlockDetail(state, node) {
  const info = node.getChild('CodeInfo');
  // The info string exactly as the parser hands it to `codeLanguages`.
  const text = info ? state.sliceDoc(info.from, info.to) : '';
  const word = /\S*/.exec(text)[0];
  // A first word like `title="x"` is metadata, not a language (as fencedCodeAt
  // reads it), checked before the fuzzy match would find `python` inside it.
  if (!word || /[="'{}]/.test(word)) return 'No language';
  const known = highlightedCodeLanguage(text);
  if (known) return `Language: ${known.name}`;
  const shown = word.length > DETAIL_LENGTH ? `${word.slice(0, DETAIL_LENGTH - 1)}…` : word;
  return `Language: ${shown} (not highlighted)`;
}

// The help topic for the character at `index`, with its detail (a heading's
// level, a code block's language), or null for ordinary text, or while the
// parse has not reached it yet.
export function markdownHelpContextAt(state, index) {
  const { length } = state.doc;
  if (index < 0 || index > length) return null;
  if (!syntaxTreeAvailable(state, Math.min(length, index + 1))) return null;
  let found = null;
  for (let node = syntaxTree(state).resolve(index, 1); node; node = node.parent) {
    const { name } = node;
    // Inside a literal container (an image's alt text too), nothing is formatting.
    if (LITERAL_BLOCKS.has(name)) return null;
    if (found) continue;
    if (name === 'FencedCode') found = { topic: 'codeBlock', detail: codeBlockDetail(state, node) };
    else if (CONTEXT_NODES[name]) found = { topic: CONTEXT_NODES[name], detail: '' };
    else if (HEADING_NODE.test(name)) found = { topic: 'heading', detail: `Level ${HEADING_NODE.exec(name)[1]}` };
    else if (name === 'ListItem') {
      // A task's own list marker is the task's too.
      if (node.getChild('Task')) found = { topic: 'task', detail: '' };
      else if (LIST_TOPICS[node.parent?.name]) found = { topic: LIST_TOPICS[node.parent.name], detail: '' };
    }
  }
  return found;
}

// The caret's (the primary selection's head) context: the character before
// it, or at a line's start the one after it.
export function caretHelpContext(state) {
  const { head } = state.selection.main;
  const line = state.doc.lineAt(head);
  return markdownHelpContextAt(state, head > line.from ? head - 1 : head);
}

// "Keep help open": a browser-local preference for whether a newly opened
// editor starts with its Markdown help expanded. Only "1" reads as checked;
// a missing, malformed or unreadable value is the unchecked default.
export const NOTES_HELP_OPEN_KEY = 'creatorcrate:notes-editor:v1:keep-help-open';
const NOTES_HELP_OPEN_VALUE = '1';
const helpStorage = () => {
  try {
    return globalThis.localStorage || null;
  } catch {
    return null;
  }
};
export function readKeepHelpOpen() {
  try {
    return helpStorage()?.getItem(NOTES_HELP_OPEN_KEY) === NOTES_HELP_OPEN_VALUE;
  } catch {
    return false;
  }
}
// true only when the storage call returned normally; never retried.
export function writeKeepHelpOpen(keep) {
  const store = helpStorage();
  if (!store) return false;
  try {
    if (keep) store.setItem(NOTES_HELP_OPEN_KEY, NOTES_HELP_OPEN_VALUE);
    else store.removeItem(NOTES_HELP_OPEN_KEY);
    return true;
  } catch {
    return false;
  }
}

const shortcutText = (shortcut) => `${MOD_LABEL}${shortcut}`;
const tooltipText = (topic) => {
  const { name, shortcut } = MARKDOWN_HELP[topic];
  return shortcut ? `${name} (${shortcutText(shortcut)})` : name;
};

// ── Toolbar: native buttons in the form's DOM, one Tab stop, arrow keys between ──

const HEADING_ITEMS = [
  { label: 'Heading 1', hint: '#', level: 1, className: 'notes-cm-menu-item--h1' },
  { label: 'Heading 2', hint: '##', level: 2, className: 'notes-cm-menu-item--h2' },
  { label: 'Heading 3', hint: '###', level: 3, className: 'notes-cm-menu-item--h3' },
  { label: 'Heading 4', hint: '####', level: 4 },
  { label: 'Heading 5', hint: '#####', level: 5 },
  { label: 'Heading 6', hint: '######', level: 6 },
  { label: 'Paragraph', hint: 'text', level: 0 },
];

let popupCount = 0;
let helpCount = 0;
const PRESSED_STATES = { active: 'true', inactive: 'false', mixed: 'mixed' };

// A toolbar button named by its help topic. Its tooltip is CreatorCrate's
// styled one (`.asset-tooltip[data-tooltip]`), never the browser's `title`.
function createButton(document, { topic, iconName, caret = false }) {
  const { name, shortcut, ariaShortcut } = MARKDOWN_HELP[topic];
  const button = document.createElement('button');
  button.type = 'button';
  button.className = 'notes-cm-button asset-tooltip';
  button.setAttribute('aria-label', name);
  button.dataset.tooltip = tooltipText(topic);
  button.dataset.notesHelp = topic;
  if (shortcut) button.setAttribute('aria-keyshortcuts', `${MOD_ARIA}+${ariaShortcut ?? shortcut}`);
  button.tabIndex = -1;
  button.append(icon(document, iconName));
  if (caret) button.append(icon(document, 'chevron', 'notes-cm-caret'));
  return button;
}

export function createCodeMirrorNotesEditor(target) {
  const { form, host, textarea } = target;
  const document = host.ownerDocument;
  const wrapper = host.parentElement;
  const releases = [];
  const listen = (element, type, handler, options) => {
    element.addEventListener(type, handler, options);
    releases.push(() => element.removeEventListener(type, handler, options));
  };

  // CodeMirror's surface: the host's shadow root, styled only by adopted sheets.
  const root = host.shadowRoot || host.attachShadow({ mode: 'open' });
  const mount = document.createElement('div');
  mount.className = 'notes-cm-mount';
  // The editor fills the host's bounded height and scrolls inside it (set
  // through the CSSOM: no stylesheet reaches into the shadow root but CodeMirror's).
  mount.style.height = '100%';
  root.replaceChildren(mount);

  const toolbar = document.createElement('div');
  toolbar.className = 'notes-cm-toolbar';
  toolbar.setAttribute('role', 'toolbar');
  toolbar.setAttribute('aria-label', 'Markdown formatting');
  if (host.id) toolbar.setAttribute('aria-controls', host.id);
  const status = document.createElement('p');
  status.className = 'notes-cm-status';
  status.setAttribute('role', 'status');

  let view = null;
  let openPopup = null;
  // The Edit table menu's reading (WP03B-2-F1): the document and selection it
  // was opened on, each edit's availability there and the cell they target.
  let tableMenu = null;
  const run = (command) => (view ? command(view) : false);
  const say = (message) => { status.textContent = message; };

  const DECLINED = 'This formatting could not be changed safely here; edit its Markdown directly.';
  // An inline toggle that changes nothing was declined: making or removing its
  // formatting would change how the Markdown reads (UX-WP02-A says so).
  const inlineCommand = (mark) => (v) => {
    const before = v.state;
    toggleInlineMark(v, mark);
    if (v.state === before) say(DECLINED);
    return true;
  };
  // A heading, list or quote command returns false when it was declined
  // (UX-WP02-B); one with nothing to change says nothing.
  const blockAction = (command) => (v) => {
    if (command(v) === false) say(DECLINED);
    return true;
  };
  // Link inside a link it cannot edit (a reference link, an image, an
  // autolink), or with selections it cannot keep apart, changes nothing and
  // says so (UX-WP02-C).
  const LINK_DECLINED = 'This link could not be edited safely here; edit its Markdown directly.';
  const linkCommand = (v) => {
    if (insertLink(v) === false) say(LINK_DECLINED);
    return true;
  };

  // A rule that cannot be placed safely changes nothing and says so (WP03A).
  const RULE_DECLINED = 'A horizontal rule could not be inserted safely here; edit its Markdown directly.';
  const ruleCommand = (v) => {
    if (insertHorizontalRule(v) === false) say(RULE_DECLINED);
    return true;
  };

  const formattingKeymap = [
    { key: 'Mod-b', run: inlineCommand('**') },
    { key: 'Mod-i', run: inlineCommand('*') },
    { key: 'Mod-e', run: inlineCommand('`') },
    { key: 'Mod-k', run: linkCommand, preventDefault: true },
  ];

  // WP03B-3: Tab and Shift+Tab in the source. CodeMirror hands a command only
  // the view, so the keydown it runs for is noted first (at the highest
  // precedence, handling nothing) for its composition and repeat. In order:
  //   1. A composing key is the input method's: nothing here runs, and
  //      CodeMirror and the browser keep it. The search and Go to Line panels,
  //      the toolbar, its menus and forms and the dialog's controls hold their
  //      own keys: this binding is the source's alone (CodeMirror's "editor"
  //      scope), never a page-wide handler.
  //   2. In a table read reliably, the next or previous cell; Tab from the
  //      last cell adds a row by Insert row below (never on a held key's
  //      repeat). Where that refuses (the row limit, a table it cannot change
  //      safely), the editor says why, and Tab moves focus on as elsewhere.
  //   3. In a fenced block's content, indent or outdent its selected lines.
  //      Where outdenting would make a line close the block early, nothing
  //      changes, the editor says why, and the key moves focus on as above.
  //   4. Otherwise the key is not taken: Tab and Shift+Tab move focus out of
  //      the source (the host keeps the dialog's own Tab handling out of it),
  //      as from Shift+Tab in the first header cell, or with nothing to
  //      outdent. CodeMirror's own Ctrl+M (Shift+Alt+M on a Mac) switches Tab
  //      to moving focus everywhere, and back.
  let keyEvent = null;
  const keyEventNote = Prec.highest(EditorView.domEventHandlers({
    keydown(event) {
      keyEvent = event;
      return false;
    },
  }));
  const composing = (v) => Boolean(v.composing || v.compositionStarted || keyEvent?.isComposing || keyEvent?.keyCode === 229);
  const tabCommand = (direction) => (v) => {
    if (composing(v)) return false;
    const table = navigateTableCell(v, direction, { addRow: !keyEvent?.repeat });
    if (table.handled) return true;
    if (table.reason) {
      say(table.reason);
      return false;
    }
    const code = indentCode(v, direction);
    if (code.reason) say(code.reason);
    return code.handled;
  };
  const codeEnter = (v) => {
    if (composing(v)) return false;
    const spec = codeNewlineChange(v.state);
    if (!spec) return false;
    v.dispatch({ ...spec, scrollIntoView: true, userEvent: 'input' });
    return true;
  };
  // Enter goes before Markdown's own (high-precedence) Enter, which leaves
  // code to CodeMirror's.
  const sourceKeymap = Prec.high(keymap.of([
    { key: 'Tab', run: tabCommand(1), shift: tabCommand(-1) },
    { key: 'Enter', run: codeEnter },
  ]));

  const labelText = (host.getAttribute('aria-labelledby') || '').split(/\s+/).filter(Boolean)
    .map((id) => document.getElementById(id))
    .filter((element) => element && form.contains(element))
    .map((element) => element.textContent.trim())
    .join(' ') || 'Content';

  const extensions = [
    keyEventNote,
    sourceKeymap,
    highlightSpecialChars(),
    history(),
    isolateReplacements,
    drawSelection(),
    dropCursor(),
    EditorState.allowMultipleSelections.of(true),
    bracketMatching(),
    highlightActiveLine(),
    highlightSelectionMatches(),
    EditorView.lineWrapping,
    markdown({ base: markdownLanguage, codeLanguages: highlightedCodeLanguage }),
    syntaxHighlighting(notesHighlightStyle),
    codeBlockHighlighter,
    search({ top: true }),
    // Go to Line's submit button, capitalized as CreatorCrate's buttons are.
    EditorState.phrases.of({ go: 'Go' }),
    keymap.of([...formattingKeymap, ...searchKeymap, ...historyKeymap, ...defaultKeymap]),
    notesTheme,
    EditorView.contentAttributes.of({ 'aria-label': labelText, spellcheck: 'true', autocapitalize: 'sentences' }),
    EditorView.updateListener.of((update) => {
      if (update.docChanged) say('');
      if (update.docChanged || update.selectionSet || update.transactions.length > 0) refreshToolbar();
      sourceHelpUpdate(update);
      panelsUpdate();
      gotoLineUpdate(update);
      tableMenuUpdate(update);
    }),
  ];
  // Set once the editor is mounted (M3-QA-F1): tracks CodeMirror's panels.
  let panelsUpdate = () => {};

  // Go to Line's panel lives in the editor's shadow root, where CodeMirror's
  // own check for focus in it (the page's activeElement) never sees it, so
  // closing it would leave focus nowhere. Closed (Go, Enter, Escape or ×)
  // with its focus lost, focus returns to the source; focus the writer has
  // moved elsewhere stays there.
  //
  // WP03B-1-F1: the panel is CodeMirror's own, and so are its entry's
  // meanings, but this editor owns what it does: Escape from anywhere in it
  // closes only it; Go reads the current source, never the one the panel
  // opened on; its invalid-entry message lasts only while that entry does;
  // and it is brought into view when it takes focus. CodeMirror adds the
  // panel's state field to the state when it first opens one, and its
  // deferred close then reads that field from whatever state the editor has:
  // a new start (setMarkdown) carries the field, so that read finds it.
  let gotoLineOpen = false;
  let dialogField = null;
  // The status message for the open panel's invalid entry, while it shows.
  let gotoLineInvalid = null;
  const gotoLinePanel = () => (view ? getDialog(view, 'cm-goto-line') : null);
  // Set beside the entry scroll, which they share their measures with.
  let revealGotoLine = () => {};
  let cancelReveal = () => {};
  const clearGotoLineInvalid = () => {
    if (gotoLineInvalid !== null && status.textContent === gotoLineInvalid) say('');
    gotoLineInvalid = null;
  };
  // The field CodeMirror's dialogs live in, from the effect that added it.
  const findDialogField = (update) => {
    for (const tr of update.transactions) {
      for (const effect of tr.effects) {
        if (!effect.is(StateEffect.appendConfig)) continue;
        for (const part of [effect.value].flat(Infinity)) {
          if (!(part instanceof StateField)) continue;
          const dialogs = update.state.field(part, false);
          if (Array.isArray(dialogs) && dialogs.length && dialogs.every((each) => typeof each === 'function')) return part;
        }
      }
    }
    return null;
  };
  const gotoLineFocusLost = () => {
    const active = document.activeElement;
    if (!active || active === document.body || active === host.closest('dialog')) return true;
    return active === host && !root.activeElement;
  };
  // Go to Line forms a composing Enter holds from submitting (WP03B-1-F3):
  // a hold goes with its form when the panel closes or the state is reset,
  // and all go with the editor.
  const compositionHolds = gotoLineCompositionHolds();
  releases.push(() => compositionHolds.releaseAll());
  // Closes the panel as its × does, focus going back to the source first.
  const closeGotoLine = (panel) => {
    if (!view) return;
    view.focus();
    panel?.querySelector('.cm-dialog-close')?.click();
  };
  function gotoLineUpdate(update) {
    const open = Boolean(getDialog(update.view, 'cm-goto-line'));
    if (open && !dialogField) dialogField = findDialogField(update);
    if (open === gotoLineOpen) return;
    gotoLineOpen = open;
    if (open) {
      revealGotoLine();
      return;
    }
    clearGotoLineInvalid();
    cancelReveal();
    compositionHolds.releaseAll();
    const closedOn = update.view;
    queueMicrotask(() => {
      // Only this editor, still open, with no panel opened since.
      if (view !== closedOn || gotoLineOpen) return;
      if (!view.hasFocus && gotoLineFocusLost()) view.focus();
    });
  }
  // An open Edit table menu read from an earlier document or selection shows
  // none of its edits as available any longer (WP03B-2-F1).
  function tableMenuUpdate(update) {
    if (!tableMenu || tableMenuCurrent(update.state)) return;
    tableMenu = null;
    if (openPopup === tableEdit.popup) {
      showTableMenu({}, TABLE_MENU_STALE);
    }
  }
  const createState = (doc) => EditorState.create({ doc, extensions: dialogField ? [extensions, dialogField] : extensions });

  // ── Popups (menus and the table size form) ──
  function closePopup({ returnFocus = false } = {}) {
    if (!openPopup) return;
    const closing = openPopup;
    const { trigger, panel } = closing;
    openPopup = null;
    // However it closes (Escape, an outside press, its toggle, another menu
    // opening, an item chosen), a popup's own hold on what it was opened for
    // ends with it (WP03B-2-F2).
    closing.onClose?.();
    panel.hidden = true;
    trigger.setAttribute('aria-expanded', 'false');
    toolbar.classList.remove('notes-cm-toolbar--popup-open');
    document.removeEventListener('pointerdown', onOutsidePointer, true);
    if (returnFocus) trigger.focus();
  }
  function onOutsidePointer(event) {
    if (openPopup && !openPopup.container.contains(event.target)) closePopup();
  }
  function showPopup(popup, focusTarget) {
    if (openPopup && openPopup !== popup) closePopup();
    openPopup = popup;
    popup.panel.hidden = false;
    popup.panel.classList.remove('notes-cm-popup--end');
    const box = popup.panel.getBoundingClientRect();
    const limit = Math.min(document.documentElement.clientWidth, toolbar.getBoundingClientRect().right);
    if (box.right > limit) popup.panel.classList.add('notes-cm-popup--end');
    if (popup.fit) fitPopup(popup.panel);
    popup.trigger.setAttribute('aria-expanded', 'true');
    // No tooltip shows over an open menu or form.
    toolbar.classList.add('notes-cm-toolbar--popup-open');
    document.addEventListener('pointerdown', onOutsidePointer, true);
    focusTarget?.focus();
    // Opened on its first option, the Code block menu shows its note above
    // it from the start, not scrolled past it (UX-WP02-C-F1).
    if (popup.fit && focusTarget === popup.panel.querySelector('[role="menuitem"]')) popup.panel.scrollTop = 0;
  }

  // The part of the screen a popup can be seen in: the viewport, cut by every
  // ancestor that clips what overflows it (the Notes dialog, its body), read
  // past the editor's shadow root to the page around it (the tooltips' own
  // bounds stop at the shadow root).
  function popupBounds(element) {
    let left = 0;
    let right = document.documentElement.clientWidth;
    for (let node = element.parentElement ?? element.getRootNode().host; node;
      node = node.parentElement ?? node.getRootNode().host) {
      if (getComputedStyle(node).overflowX === 'visible') continue;
      const start = node.getBoundingClientRect().left + node.clientLeft;
      left = Math.max(left, start);
      right = Math.min(right, start + node.clientWidth);
    }
    return { left, right };
  }
  // The Code block menu stays wholly where it can be seen (UX-WP02-C-F1): on a
  // narrow screen its placement under the trigger may start past the dialog's
  // edge, so it moves back inside; wider than the room there, its note wraps
  // to the options' width, and then the menu narrows to the room.
  const POPUP_GUTTER = 4;
  function fitPopup(panel) {
    panel.classList.remove('notes-cm-popup--constrained');
    panel.style.removeProperty('translate');
    panel.style.removeProperty('max-width');
    panel.style.removeProperty('min-width');
    const bounds = popupBounds(panel);
    const room = bounds.right - bounds.left;
    const gutter = room > 2 * POPUP_GUTTER ? POPUP_GUTTER : 0;
    const from = bounds.left + gutter;
    const to = bounds.right - gutter;
    let box = panel.getBoundingClientRect();
    if (box.width > to - from) {
      panel.classList.add('notes-cm-popup--constrained');
      box = panel.getBoundingClientRect();
    }
    if (box.width > to - from) {
      panel.style.minWidth = '0';
      panel.style.maxWidth = `${Math.max(0, to - from)}px`;
      box = panel.getBoundingClientRect();
    }
    const shift = box.left < from ? from - box.left : box.right > to ? Math.max(to - box.right, from - box.left) : 0;
    if (shift !== 0) panel.style.translate = `${shift}px 0`;
  }

  function createPopup({ button, role, label }) {
    const container = document.createElement('div');
    container.className = 'notes-cm-popup-anchor';
    const panel = document.createElement('div');
    panel.className = `notes-cm-popup notes-cm-popup--${role}`;
    panel.id = `notes-cm-popup-${popupCount += 1}`;
    panel.setAttribute('role', role);
    panel.setAttribute('aria-label', label);
    panel.hidden = true;
    // Its menu items and fields show their control's help.
    panel.dataset.notesHelp = button.dataset.notesHelp;
    button.setAttribute('aria-haspopup', role);
    button.setAttribute('aria-expanded', 'false');
    button.setAttribute('aria-controls', panel.id);
    container.append(button, panel);
    const popup = { container, trigger: button, panel };
    listen(panel, 'keydown', (event) => {
      if (event.key !== 'Escape') return;
      // The popup closes; the Notes dialog does not.
      event.preventDefault();
      event.stopPropagation();
      closePopup({ returnFocus: true });
    });
    listen(container, 'focusout', (event) => {
      if (openPopup === popup && event.relatedTarget && !container.contains(event.relatedTarget)) closePopup();
    });
    return popup;
  }

  function createMenu({ topic, iconName, items, onSelect, caret = true, onOpen = null }) {
    const button = createButton(document, { topic, iconName, caret });
    const popup = createPopup({ button, role: 'menu', label: MARKDOWN_HELP[topic].name });
    const entries = items.map((item) => {
      const entry = document.createElement('button');
      entry.type = 'button';
      entry.className = `notes-cm-menu-item${item.className ? ` ${item.className}` : ''}`;
      entry.setAttribute('role', 'menuitem');
      entry.tabIndex = -1;
      const text = document.createElement('span');
      text.textContent = item.label;
      entry.append(text);
      if (item.hint) {
        const hint = document.createElement('span');
        hint.className = 'notes-cm-menu-hint';
        hint.textContent = item.hint;
        hint.setAttribute('aria-hidden', 'true');
        entry.append(hint);
      }
      listen(entry, 'click', () => {
        // An item chosen from its open menu takes what that menu holds before
        // closing it releases it (WP03B-2-F2); one activated while its menu is
        // closed (hidden, dismissed) takes nothing.
        const open = openPopup === popup;
        const claim = open && popup.claim ? popup.claim() : null;
        closePopup();
        onSelect(item, { open, claim });
      });
      popup.panel.append(entry);
      return entry;
    });
    const focusEntry = (index) => entries[(index + entries.length) % entries.length].focus();
    // `onOpen` may mark entries unavailable (aria-disabled): they stay in the
    // arrow-key order, but a menu opened from its start opens on the first
    // available one.
    const opening = (index) => {
      onOpen?.();
      if (index !== 0) return entries[index];
      return entries.find((entry) => entry.getAttribute('aria-disabled') !== 'true') ?? entries[0];
    };
    listen(button, 'click', () => {
      if (openPopup === popup) closePopup();
      else showPopup(popup, opening(0));
    });
    listen(button, 'keydown', (event) => {
      if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return;
      event.preventDefault();
      event.stopPropagation();
      showPopup(popup, opening(event.key === 'ArrowDown' ? 0 : entries.length - 1));
    });
    listen(popup.panel, 'keydown', (event) => {
      const index = entries.indexOf(document.activeElement);
      const moves = { ArrowDown: index + 1, ArrowUp: index - 1, Home: 0, End: entries.length - 1 };
      if (!(event.key in moves)) return;
      event.preventDefault();
      event.stopPropagation();
      focusEntry(moves[event.key]);
    });
    return { popup, button, entries };
  }

  // ── Toolbar contents ──
  const groups = [];
  const addGroup = (label, ...nodes) => {
    const group = document.createElement('div');
    group.className = 'notes-cm-group';
    group.setAttribute('role', 'group');
    group.setAttribute('aria-label', label);
    group.append(...nodes);
    groups.push(group);
    return group;
  };
  const commandButton = (spec, command) => {
    const button = createButton(document, spec);
    listen(button, 'click', () => {
      closePopup();
      run(command);
    });
    return button;
  };

  const heading = createMenu({
    topic: 'heading',
    iconName: 'heading',
    items: HEADING_ITEMS,
    onSelect: (item) => run(blockAction((v) => setHeading(v, item.level))),
  });
  // The menu offers every ATX level, 1–6 (WP03B-1), so no level is left for
  // the read-only note UX-WP02-B-F4 showed for Heading 5 and 6.
  const codeBlock = createMenu({
    topic: 'codeBlock',
    iconName: 'codeBlock',
    items: [
      { label: 'Plain text', hint: '', language: '' },
      ...CODE_LANGUAGES.map(({ id, name }) => ({ label: name, hint: id, language: id })),
    ],
    onSelect: (item) => {
      if (run((v) => setCodeBlockLanguage(v, item.language)) === false && view) {
        say('This code block’s language could not be changed safely here; edit its Markdown directly.');
        view.focus();
      }
    },
  });
  // A language the menu does not offer, or a fence it cannot read, is shown
  // as read-only text above the options (UX-WP02-C).
  const codeNote = document.createElement('p');
  codeNote.className = 'notes-cm-menu-note';
  codeNote.id = `${codeBlock.popup.panel.id}-note`;
  codeNote.hidden = true;
  codeBlock.popup.panel.prepend(codeNote);
  codeBlock.popup.fit = true;
  codeBlock.popup.panel.setAttribute('aria-describedby', codeNote.id);
  const CODE_ITEMS = [{ language: '' }, ...CODE_LANGUAGES.map(({ id }) => ({ language: id }))];

  // Table size: two labelled number fields. They have no names, so the Notes
  // form never submits them, and Enter inserts rather than submitting. A size
  // that is not a whole number within its limit inserts nothing and is never
  // clamped: the form stays open on that field, which says why (WP03B-2).
  const tableButton = createButton(document, { topic: 'table', iconName: 'table', caret: true });
  const tablePopup = createPopup({ button: tableButton, role: 'dialog', label: 'Insert table' });
  const sizeField = (labelTextValue, value, max) => {
    const field = document.createElement('label');
    field.className = 'notes-cm-size-field';
    const caption = document.createElement('span');
    caption.textContent = labelTextValue;
    const input = document.createElement('input');
    input.type = 'number';
    input.inputMode = 'numeric';
    input.min = '1';
    input.max = String(max);
    input.value = String(value);
    field.append(caption, input);
    return { field, input };
  };
  const columnsField = sizeField('Columns', 3, TABLE_LIMITS.columns);
  const rowsField = sizeField('Rows', 2, TABLE_LIMITS.rows);
  const insertTableButton = document.createElement('button');
  insertTableButton.type = 'button';
  insertTableButton.className = 'button button-small notes-cm-insert-table';
  insertTableButton.textContent = 'Insert';
  const sizeRow = document.createElement('div');
  sizeRow.className = 'notes-cm-size-row';
  sizeRow.append(columnsField.field, rowsField.field);
  const sizeHint = document.createElement('p');
  sizeHint.className = 'notes-cm-size-hint';
  sizeHint.id = `${tablePopup.panel.id}-hint`;
  sizeHint.textContent = `Up to ${TABLE_LIMITS.columns} columns and ${TABLE_LIMITS.rows} rows below the header.`;
  const sizeError = document.createElement('p');
  sizeError.className = 'notes-cm-size-error';
  sizeError.id = `${tablePopup.panel.id}-error`;
  sizeError.setAttribute('aria-live', 'polite');
  sizeError.hidden = true;
  for (const { input } of [columnsField, rowsField]) input.setAttribute('aria-describedby', `${sizeHint.id} ${sizeError.id}`);
  tablePopup.panel.append(sizeRow, sizeHint, sizeError, insertTableButton);
  const sizeFields = [
    { field: columnsField, max: TABLE_LIMITS.columns, noun: 'columns' },
    { field: rowsField, max: TABLE_LIMITS.rows, noun: 'rows' },
  ];
  const clearSizeError = () => {
    sizeError.hidden = true;
    sizeError.textContent = '';
    for (const { field } of sizeFields) field.input.removeAttribute('aria-invalid');
  };
  const commitTable = () => {
    const sizes = sizeFields.map(({ field, max }) => tableDimension(field.input.value, max));
    const invalid = sizeFields.filter((_, index) => sizes[index] === null);
    if (invalid.length) {
      sizeFields.forEach(({ field }, index) => {
        if (sizes[index] === null) field.input.setAttribute('aria-invalid', 'true');
        else field.input.removeAttribute('aria-invalid');
      });
      sizeError.textContent = invalid.map(({ max, noun }) => `Enter a whole number of ${noun} from 1 to ${max}.`).join(' ');
      sizeError.hidden = false;
      invalid[0].field.input.focus();
      invalid[0].field.input.select();
      return;
    }
    clearSizeError();
    closePopup();
    const result = run((v) => insertTable(v, sizes[0], sizes[1]));
    if (result && !result.ok) say(result.reason);
  };
  listen(insertTableButton, 'click', commitTable);
  for (const input of [columnsField.input, rowsField.input]) {
    listen(input, 'keydown', (event) => {
      if (event.key !== 'Enter') return;
      event.preventDefault();
      commitTable();
    });
  }
  listen(tableButton, 'click', () => {
    if (openPopup === tablePopup) closePopup();
    else {
      clearSizeError();
      showPopup(tablePopup, columnsField.input);
    }
  });

  // Edit table (WP03B-2): the table's row and column edits in one menu, on
  // the button WP01's Add table row held (its edit is Insert row below).
  // Enabled with the cursor in a table. Opening it reads the table and checks
  // each edit, changing nothing: an edit that cannot apply there is marked
  // unavailable, and a table that cannot be read reliably says so above
  // them. Choosing an unavailable edit changes nothing and says why.
  const TABLE_EDIT_ITEMS = [
    { label: 'Insert row above', edit: 'rowAbove' },
    { label: 'Insert row below', edit: 'rowBelow' },
    { label: 'Delete row', edit: 'deleteRow' },
    { label: 'Insert column left', edit: 'columnLeft', className: 'notes-cm-menu-item--group-start' },
    { label: 'Insert column right', edit: 'columnRight' },
    { label: 'Delete column', edit: 'deleteColumn' },
  ];
  const tableNote = document.createElement('p');
  const tableEdit = createMenu({
    topic: 'tableEdit',
    iconName: 'tableEdit',
    items: TABLE_EDIT_ITEMS,
    // No caret, as Go to heading: the toolbar keeps its width.
    caret: false,
    onOpen: () => {
      if (!view) return;
      const { state } = view;
      const states = tableEditStates(state);
      tableMenu = { doc: state.doc, selection: state.selection, states };
      showTableMenu(states.edits, states.ok ? '' : states.reason);
    },
    // WP03B-2-F1: an edit applies only from the reading the menu shows. Once
    // the note or its selection changes (typing, Undo or Redo, a new start,
    // the cursor moving), every item is unavailable until the menu is opened
    // again; an unavailable item, chosen, changes nothing and says why.
    //
    // WP03B-2-F2: the menu's reading is its authority, held only while that
    // menu is open. Dismissing it (Escape, an outside press, its toggle,
    // another menu opening) revokes it, and choosing an item consumes it, so
    // an item activated once its menu has closed changes nothing, even with
    // the document and selection as the menu read them. Opening the menu
    // again reads afresh. Such an item says, as a stale one does, that the
    // menu must be opened again.
    onSelect: (item, { claim }) => {
      if (!view) return;
      const opened = claim && tableMenuCurrent(view.state, claim) ? claim : null;
      const allowed = opened ? opened.states.edits[item.edit] : TABLE_MENU_STALE;
      if (allowed !== true) {
        say(allowed);
        view.focus();
        return;
      }
      const result = editTable(view, item.edit, opened.states.target);
      if (!result.ok) say(result.reason);
    },
  });
  function showTableMenu(edits, note) {
    tableEdit.entries.forEach((entry, index) => {
      if (edits[TABLE_EDIT_ITEMS[index].edit] === true) entry.removeAttribute('aria-disabled');
      else entry.setAttribute('aria-disabled', 'true');
    });
    tableNote.textContent = note;
    tableNote.hidden = !note;
  }
  // Whether the menu's reading is of this very document and selection.
  function tableMenuCurrent(state, reading = tableMenu) {
    return Boolean(reading && reading.doc === state.doc && reading.selection.eq(state.selection));
  }
  // The open menu's reading, taken by the item chosen from it; any closing
  // of the menu revokes whatever is left (WP03B-2-F2).
  tableEdit.popup.claim = () => {
    const reading = tableMenu;
    tableMenu = null;
    return reading;
  };
  tableEdit.popup.onClose = () => { tableMenu = null; };
  tableNote.className = 'notes-cm-menu-note';
  tableNote.id = `${tableEdit.popup.panel.id}-note`;
  tableNote.hidden = true;
  tableEdit.popup.panel.prepend(tableNote);
  tableEdit.popup.fit = true;
  tableEdit.popup.panel.classList.add('notes-cm-popup--table');
  tableEdit.popup.panel.setAttribute('aria-describedby', tableNote.id);
  const tableEditButton = tableEdit.button;

  const undoButton = commandButton({ topic: 'undo', iconName: 'undo' }, (v) => { undo(v); v.focus(); });
  const redoButton = commandButton({ topic: 'redo', iconName: 'redo' }, (v) => { redo(v); v.focus(); });
  const searchButton = commandButton({ topic: 'search', iconName: 'search' }, (v) => {
    if (searchPanelOpen(v.state)) closeSearchPanel(v);
    else openSearchPanel(v);
  });
  searchButton.setAttribute('aria-pressed', 'false');

  // ── Navigation (WP03B-1): moves the caret, never the Markdown ──
  // Go to heading: a menu of the note's headings, read from the parse each
  // time it opens (never on a selection or edit), so it lists the source as
  // it is then. Each item goes to its heading's own position in that very
  // document; a document that has changed since is never navigated by it.
  // No caret: with one, the desktop toolbar no longer fits one row; the
  // trigger still says it opens a menu (aria-haspopup, aria-expanded).
  const outlineButton = createButton(document, { topic: 'outline', iconName: 'outline' });
  const outlinePopup = createPopup({ button: outlineButton, role: 'menu', label: MARKDOWN_HELP.outline.name });
  outlinePopup.fit = true;
  outlinePopup.panel.classList.add('notes-cm-popup--outline');
  // Focusable itself, so a menu with no headings still takes Escape.
  outlinePopup.panel.tabIndex = -1;
  const outlineNote = document.createElement('p');
  outlineNote.className = 'notes-cm-menu-note';
  outlineNote.id = `${outlinePopup.panel.id}-note`;
  outlineNote.hidden = true;
  outlinePopup.panel.append(outlineNote);
  outlinePopup.panel.setAttribute('aria-describedby', outlineNote.id);
  let outline = { doc: null, headings: [], entries: [] };
  const OUTLINE_LABEL_LENGTH = 120;
  const buildOutline = () => {
    for (const entry of outline.entries) entry.remove();
    const { state } = view;
    const read = documentHeadings(state);
    const headings = read ? read.headings : [];
    const { head } = state.selection.main;
    // The heading the caret is under: the last one starting at or before it.
    let current = -1;
    headings.forEach((each, index) => { if (each.from <= head) current = index; });
    const entries = headings.map((each, index) => {
      const entry = document.createElement('button');
      entry.type = 'button';
      entry.className = 'notes-cm-menu-item notes-cm-outline-item';
      entry.dataset.level = String(each.level);
      entry.setAttribute('role', 'menuitem');
      entry.tabIndex = -1;
      const shown = each.text || 'Untitled heading';
      const name = shown.length > OUTLINE_LABEL_LENGTH ? `${shown.slice(0, OUTLINE_LABEL_LENGTH - 1)}…` : shown;
      entry.setAttribute('aria-label', `${name}, heading ${each.level}, line ${each.line}`);
      const text = document.createElement('span');
      text.className = `notes-cm-outline-label${each.text ? '' : ' notes-cm-outline-label--empty'}`;
      text.textContent = shown;
      const hint = document.createElement('span');
      hint.className = 'notes-cm-menu-hint';
      hint.setAttribute('aria-hidden', 'true');
      hint.textContent = `H${each.level} · ${each.line}`;
      entry.append(text, hint);
      if (index === current) entry.setAttribute('aria-current', 'location');
      outlinePopup.panel.append(entry);
      return entry;
    });
    let note = '';
    if (!read) note = 'Headings could not be read yet. Try again in a moment.';
    // An incomplete list (WP03B-1-F1) never says the note has no headings.
    else if (!read.complete) {
      note = headings.length
        ? 'Headings after raw HTML are not listed.'
        : 'No headings can be listed: from raw HTML on, where its Markdown ends is uncertain.';
    } else if (!headings.length) note = 'No headings in this note.';
    outlineNote.textContent = note;
    outlineNote.hidden = !note;
    outline = { doc: state.doc, headings, entries, current };
  };
  const openOutline = (pick) => {
    if (!view) return;
    buildOutline();
    const { entries, current } = outline;
    showPopup(outlinePopup, entries.length ? entries[pick(entries, current)] : outlinePopup.panel);
  };
  listen(outlineButton, 'click', () => {
    if (openPopup === outlinePopup) closePopup();
    else openOutline((entries, current) => Math.max(0, current));
  });
  listen(outlineButton, 'keydown', (event) => {
    if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return;
    event.preventDefault();
    event.stopPropagation();
    openOutline((entries) => (event.key === 'ArrowDown' ? 0 : entries.length - 1));
  });
  listen(outlinePopup.panel, 'keydown', (event) => {
    const { entries } = outline;
    if (!entries.length) return;
    const index = entries.indexOf(document.activeElement);
    const moves = { ArrowDown: index + 1, ArrowUp: index - 1, Home: 0, End: entries.length - 1 };
    if (!(event.key in moves)) return;
    event.preventDefault();
    event.stopPropagation();
    entries[(moves[event.key] + entries.length) % entries.length].focus();
  });
  listen(outlinePopup.panel, 'click', (event) => {
    const index = outline.entries.indexOf(event.target.closest?.('.notes-cm-outline-item'));
    if (index < 0) return;
    closePopup();
    if (!view) return;
    if (!goToHeading(view, outline.headings[index], outline.doc)) {
      say('The note changed since its headings were listed. Open Go to heading again.');
    }
    view.focus();
  });

  // Go to line: CodeMirror's own command and panel (Mod-Alt-g as well).
  const gotoLineButton = commandButton({ topic: 'gotoLine', iconName: 'gotoLine' }, (v) => gotoLine(v));

  // The inline toggles show the formatting at the caret or selection.
  const formatButtons = {
    bold: commandButton({ topic: 'bold', iconName: 'bold' }, inlineCommand('**')),
    italic: commandButton({ topic: 'italic', iconName: 'italic' }, inlineCommand('*')),
    strikethrough: commandButton({ topic: 'strikethrough', iconName: 'strike' }, inlineCommand('~~')),
    code: commandButton({ topic: 'code', iconName: 'code' }, inlineCommand('`')),
  };
  for (const button of Object.values(formatButtons)) button.setAttribute('aria-pressed', 'false');
  // The block toggles show the formatting of the selected lines (UX-WP02-B).
  const blockButtons = {
    quote: commandButton({ topic: 'quote', iconName: 'quote' }, blockAction(toggleQuote)),
    bullet: commandButton({ topic: 'bullet', iconName: 'bullet' }, blockAction((v) => toggleList(v, 'bullet'))),
    ordered: commandButton({ topic: 'ordered', iconName: 'ordered' }, blockAction((v) => toggleList(v, 'ordered'))),
    task: commandButton({ topic: 'task', iconName: 'task' }, blockAction((v) => toggleList(v, 'task'))),
  };
  for (const button of Object.values(blockButtons)) button.setAttribute('aria-pressed', 'false');

  addGroup('Text',
    heading.popup.container,
    formatButtons.bold,
    formatButtons.italic,
    formatButtons.strikethrough);
  addGroup('Blocks', blockButtons.quote, blockButtons.bullet, blockButtons.ordered, blockButtons.task);
  addGroup('Insert',
    commandButton({ topic: 'link', iconName: 'link' }, linkCommand),
    formatButtons.code,
    codeBlock.popup.container,
    commandButton({ topic: 'rule', iconName: 'rule' }, ruleCommand));
  addGroup('Table', tablePopup.container, tableEdit.popup.container);
  // Navigation sits with Find at the toolbar's end, apart from formatting
  // (WP03B-1): one group, so the desktop toolbar keeps to one row.
  addGroup('History, navigation and search', undoButton, redoButton, outlinePopup.container, gotoLineButton, searchButton)
    .classList.add('notes-cm-group--end');
  toolbar.append(...groups);

  // Roving focus: the toolbar is one Tab stop; arrow keys, Home and End move
  // between its controls (not into an open menu).
  const toolbarControls = () => Array.from(toolbar.querySelectorAll('.notes-cm-button')).filter((button) => !button.disabled);
  let rovingButton = null;
  const setRoving = (button) => {
    rovingButton = button;
    toolbar.querySelectorAll('.notes-cm-button').forEach((each) => { each.tabIndex = each === button ? 0 : -1; });
  };
  listen(toolbar, 'focusin', (event) => {
    if (event.target.classList?.contains('notes-cm-button')) setRoving(event.target);
  });
  listen(toolbar, 'keydown', (event) => {
    if (!event.target.classList?.contains('notes-cm-button')) return;
    const controls = toolbarControls();
    const index = controls.indexOf(event.target);
    const moves = { ArrowRight: index + 1, ArrowLeft: index - 1, Home: 0, End: controls.length - 1 };
    if (!(event.key in moves) || index < 0) return;
    event.preventDefault();
    closePopup();
    controls[(moves[event.key] + controls.length) % controls.length].focus();
  });
  // A pointer press keeps focus (and the selection) in the editor.
  listen(toolbar, 'mousedown', (event) => {
    if (event.target.closest?.('.notes-cm-button, .notes-cm-menu-item')) event.preventDefault();
  });

  // ── Markdown help: a disclosure strip between the toolbar and the editor ──
  // It only shows text: nothing in it edits the source, takes the editor's
  // selection, or joins the form. Its controls (the topic picker's radios and
  // "Keep help open") name the picker as their form owner, which is no form,
  // so the Notes form never submits, resets or reads them.
  const helpId = `notes-cm-help-${helpCount += 1}`;
  const help = document.createElement('div');
  help.className = 'notes-cm-help';
  const helpHeader = document.createElement('div');
  helpHeader.className = 'notes-cm-help-header';
  const helpToggle = document.createElement('button');
  helpToggle.type = 'button';
  helpToggle.className = 'notes-cm-help-toggle';
  helpToggle.id = `${helpId}-toggle`;
  helpToggle.setAttribute('aria-controls', `${helpId}-body`);
  const helpToggleText = document.createElement('span');
  helpToggleText.textContent = 'Markdown help';
  helpToggle.append(icon(document, 'help', 'notes-cm-help-icon'), helpToggleText, icon(document, 'chevron', 'notes-cm-help-chevron'));
  const pickerId = `${helpId}-topic`;
  // "Keep open": whether a newly opened editor starts expanded. It is stored
  // at once; expanding or collapsing this editor never changes it. It shows
  // only while the help is expanded (UX-WP01-F6), over the end of the
  // disclosure row, which spans the header's full width beneath it.
  const keepLabel = document.createElement('label');
  keepLabel.className = 'notes-cm-help-keep';
  const keepOpen = document.createElement('input');
  keepOpen.type = 'checkbox';
  keepOpen.id = `${helpId}-keep`;
  keepOpen.setAttribute('form', pickerId);
  keepOpen.checked = readKeepHelpOpen();
  const keepText = document.createElement('span');
  keepText.textContent = 'Keep open';
  keepLabel.append(keepOpen, keepText);
  helpHeader.append(helpToggle, keepLabel);
  const helpBody = document.createElement('div');
  helpBody.className = 'notes-cm-help-body';
  helpBody.id = `${helpId}-body`;
  helpBody.setAttribute('role', 'group');
  helpBody.setAttribute('aria-labelledby', helpToggle.id);

  // The topic picker is CreatorCrate's single-select dropdown (the markup of
  // dropdown.singleSelect, initialized by dropdowns.js; the page's document
  // delegation opens, closes and selects it, inside the dialog's scrolling
  // body as a fixed overlay).
  const picker = document.createElement('fieldset');
  picker.className = 'field asset-filter-multiselect-field notes-cm-help-picker';
  const pickerLegend = document.createElement('legend');
  pickerLegend.className = 'sr-only';
  pickerLegend.textContent = 'Help topic';
  const dropdown = document.createElement('details');
  dropdown.className = 'asset-filter-multiselect asset-filter-multiselect--sized cc-dropdown notes-cm-help-dropdown';
  dropdown.id = pickerId;
  dropdown.setAttribute('data-cc-dropdown', '');
  dropdown.dataset.ccDropdownMode = 'single';
  const pickerSummary = document.createElement('summary');
  pickerSummary.id = `${pickerId}-trigger`;
  pickerSummary.setAttribute('aria-controls', `${pickerId}-options`);
  pickerSummary.setAttribute('aria-expanded', 'false');
  pickerSummary.setAttribute('aria-label', `Help topic: ${MARKDOWN_HELP[MARKDOWN_HELP_GENERAL].name}`);
  const pickerPrefix = document.createElement('span');
  pickerPrefix.className = 'notes-cm-help-picker-prefix';
  pickerPrefix.setAttribute('aria-hidden', 'true');
  pickerPrefix.textContent = 'Topic:';
  const pickerText = document.createElement('span');
  pickerText.className = 'asset-filter-multiselect-summary';
  pickerText.setAttribute('data-cc-dropdown-summary', '');
  const pickerCurrent = document.createElement('span');
  pickerCurrent.className = 'asset-filter-multiselect-summary-current';
  pickerCurrent.setAttribute('data-cc-dropdown-summary-current', '');
  const pickerWidth = document.createElement('span');
  pickerWidth.className = 'asset-filter-multiselect-summary-width';
  pickerWidth.setAttribute('aria-hidden', 'true');
  pickerText.append(pickerCurrent, pickerWidth);
  pickerSummary.append(pickerPrefix, pickerText);
  const pickerPanel = document.createElement('div');
  pickerPanel.id = `${pickerId}-options`;
  pickerPanel.className = 'asset-filter-multiselect-panel notes-cm-help-picker-panel';
  pickerPanel.setAttribute('role', 'radiogroup');
  pickerPanel.setAttribute('aria-label', 'Help topics');
  dropdown.append(pickerSummary, pickerPanel);
  picker.append(pickerLegend, dropdown);

  // Only the current topic is laid out, so the strip is as tall as the topic
  // shown and no taller (UX-WP01-F6): its height may change with the topic,
  // and that height comes out of the editor's. A topic read from the source
  // may add one line of detail to its heading (a heading's level, a code
  // block's language), which never wraps.
  const helpTopics = document.createElement('div');
  helpTopics.className = 'notes-cm-help-topics';
  const helpPanels = new Map();
  const helpDetails = new Map();
  const topicInputs = new Map();
  for (const [topic, entry] of Object.entries(MARKDOWN_HELP)) {
    const panel = document.createElement('div');
    panel.className = 'notes-cm-help-topic';
    panel.dataset.topic = topic;
    const heading = document.createElement('p');
    heading.className = 'notes-cm-help-heading';
    const name = document.createElement('span');
    name.className = 'notes-cm-help-name';
    name.textContent = entry.name;
    heading.append(name);
    if (topic === 'heading' || topic === 'codeBlock') {
      const detail = document.createElement('span');
      detail.className = 'notes-cm-help-context';
      heading.append(detail);
      helpDetails.set(topic, detail);
    }
    if (entry.shortcut) {
      const shortcut = document.createElement('kbd');
      shortcut.className = 'notes-cm-help-shortcut';
      shortcut.textContent = shortcutText(entry.shortcut);
      heading.append(shortcut);
    }
    const description = document.createElement('p');
    description.className = 'notes-cm-help-description';
    description.id = `${helpId}-${topic}-description`;
    description.textContent = entry.description;
    panel.append(heading, description);
    if (entry.example) {
      const example = document.createElement('div');
      example.className = 'notes-cm-help-example';
      example.id = `${helpId}-${topic}-example`;
      const caption = document.createElement('span');
      caption.className = 'notes-cm-help-example-label';
      caption.textContent = 'Markdown:';
      const code = document.createElement(entry.example.includes('\n') ? 'pre' : 'code');
      code.className = 'notes-cm-help-code';
      code.textContent = entry.example;
      example.append(caption, code);
      panel.append(example);
    }
    helpTopics.append(panel);
    helpPanels.set(topic, panel);

    const option = document.createElement('div');
    option.className = 'asset-filter-multiselect-option';
    const optionLabel = document.createElement('label');
    const input = document.createElement('input');
    input.type = 'radio';
    input.id = `${pickerId}-option-${topic}`;
    input.name = pickerId;
    input.value = topic;
    input.setAttribute('form', pickerId);
    optionLabel.htmlFor = input.id;
    const optionText = document.createElement('span');
    optionText.textContent = entry.name;
    optionLabel.append(input, optionText);
    option.append(optionLabel);
    pickerPanel.append(option);
    topicInputs.set(topic, input);
    const widthText = document.createElement('span');
    widthText.textContent = entry.name;
    pickerWidth.append(widthText);
  }
  helpTopics.append(picker);
  helpBody.append(helpTopics);
  help.append(helpHeader, helpBody);
  // Each button's accessible description is its help, read when it is focused
  // rather than announced as the strip changes.
  toolbar.querySelectorAll('.notes-cm-button[data-notes-help]').forEach((button) => {
    const topic = button.dataset.notesHelp;
    const ids = [`${helpId}-${topic}-description`];
    if (MARKDOWN_HELP[topic].example) ids.push(`${helpId}-${topic}-example`);
    button.setAttribute('aria-describedby', ids.join(' '));
  });
  // The Code block trigger's description starts with its menu's read-only
  // note (empty when there is none), then its help: one description, as
  // `aria-describedby` overrides `aria-description` (UX-WP02-B-F2 D).
  codeBlock.button.setAttribute('aria-describedby', `${codeNote.id} ${codeBlock.button.getAttribute('aria-describedby') ?? ''}`.trim());

  // The topic shown, first of:
  //   1. the toolbar control pointed to, or else keyboard-focused, while it is;
  //   2. the Markdown under the pointer in the source;
  //   3. the Markdown at the caret;
  //   4. the topic chosen in the picker (Markdown basics at first).
  // Choosing a topic sets the source's context aside until the next deliberate
  // use of the source: a caret move or edit, or the pointer moving over it.
  // The picker shows the topic shown, as its selected option.
  let chosenTopic = MARKDOWN_HELP_GENERAL;
  let hoverTopic = null;
  let focusTopic = null;
  let shownTopic = null;
  let shownDetail = '';
  // Source context, each { topic, detail } or null; read only while help is open.
  let sourceHover = null;
  let caretContext = null;
  // Whether the caret has been used since the editor opened or a topic was chosen.
  let caretLive = false;
  // The dropdown's summary follows its checked option. Its trigger text is
  // never truncated, so it carries no native `title` tooltip.
  const syncPicker = () => {
    if (!dropdown.isConnected) return;
    initializeCreatorCrateDropdown(dropdown);
    pickerSummary.removeAttribute('title');
  };
  const showTopic = (topic, detail = '') => {
    const next = helpPanels.has(topic) ? topic : MARKDOWN_HELP_GENERAL;
    const nextDetail = next === topic && helpDetails.has(next) ? detail : '';
    if (next === shownTopic && nextDetail === shownDetail) return;
    if (shownDetail) helpDetails.get(shownTopic).textContent = '';
    if (nextDetail) helpDetails.get(next).textContent = nextDetail;
    shownDetail = nextDetail;
    if (next === shownTopic) return;
    if (heldPanel) releasePanelHold();
    helpPanels.get(shownTopic)?.removeAttribute('data-current');
    helpPanels.get(next).setAttribute('data-current', '');
    shownTopic = next;
    topicInputs.forEach((input, key) => { input.checked = key === next; });
    syncPicker();
  };
  // A primary pointer pressed in the source, until CodeMirror's selection
  // gesture from it ends (UX-WP01-F6, F6-F4). The strip fits its topic, so a
  // new topic moves the source; while the gesture lasts, CodeMirror's click
  // or drag selection still reads the text under the pointer wherever it is,
  // so every change to the help's geometry the pointer, keys or the toolbar
  // would bring (a topic, a released floor or panel hold, expanding or
  // collapsing) waits until just after it: restTopic, releaseHelpFloor and
  // setHelpExpanded are the only ways to them.
  let pressed = false;
  // The pointerId of the press that began it (UX-WP01-F6-F6): isPrimary holds
  // per pointer type, so a touch is primary beside a pressed mouse. Only that
  // pointer's own release or cancellation ends the gesture, and no other
  // pointer's press takes it over.
  let pressedBy = null;
  let topicHeld = false;
  let floorReleaseHeld = false;
  // The disclosure state asked for during the gesture (null: none, or back to
  // what is shown), applied once at its end (UX-WP01-F6-F5).
  let expandHeld = null;
  // While the pointer is in the source, speaking for it, the strip may grow to
  // a new topic but never shrinks: text the pointer is arriving at does not
  // jump away from it as the topic it points at changes. Leaving the source,
  // collapsing, or keys and typing taking over from the pointer
  // (UX-WP01-F6-F1) let the strip fit its topic again.
  let helpFloor = 0;
  // A taller topic the pointer has brought shows at once (UX-WP01-F6-F2).
  // Where the source cannot scroll by all of its growth (a short note, a note
  // at its end, or a focused caret the scroll would hide), the topic's panel
  // is held, for now, to the height the source can absorb, and scrolls within
  // it: the text the pointer rests on never moves. The topic picker sits
  // outside the panel, so it is never covered. The hold ends with the
  // pointer's authority, and the topic then takes its own height.
  let heldPanel = null;
  const releasePanelHold = () => {
    if (!heldPanel) return;
    heldPanel.style.removeProperty('max-height');
    heldPanel.removeAttribute('data-held');
    heldPanel.scrollTop = 0;
    heldPanel = null;
  };
  // Lets the help fit its topic again: at once, or at the gesture's end.
  // Only collapsing or expanding the help (itself held until a gesture ends)
  // and the gesture's end clear it outright, through clearHelpFloor.
  const clearHelpFloor = () => {
    floorReleaseHeld = false;
    helpFloor = 0;
    helpBody.style.removeProperty('min-height');
    releasePanelHold();
  };
  const releaseHelpFloor = () => {
    if (pressed) floorReleaseHeld = true;
    else clearHelpFloor();
  };
  // How far the source may scroll its text up without hiding a focused
  // caret's line above its top edge: unlimited when the editor is unfocused
  // or that line is already out of view above (scrolling cannot hide it).
  const caretScrollLimit = () => {
    if (!view.hasFocus) return Infinity;
    const caret = view.coordsAtPos(view.state.selection.main.head);
    const top = view.scrollDOM.getBoundingClientRect().top;
    if (!caret || caret.bottom <= top) return Infinity;
    return Math.max(0, caret.top - top);
  };
  // How far the source could scroll its text up with the help `height` tall,
  // as the resize observer would then set it: the help's height is taken
  // from the editor's (to its minimum), then the room left to scroll, and no
  // more than keeps a focused caret's line in view, as the observer allows.
  const scrollRoomAt = (height) => {
    const scroller = view.scrollDOM;
    const property = '--notes-cm-help-height';
    const previous = wrapper.style.getPropertyValue(property);
    wrapper.style.setProperty(property, `${height}px`);
    const room = Math.min(scroller.scrollHeight - scroller.clientHeight - scroller.scrollTop, caretScrollLimit());
    if (previous) wrapper.style.setProperty(property, previous);
    else wrapper.style.removeProperty(property);
    return room;
  };
  // The most of a growth from `before` the source can absorb by scrolling:
  // all of it, or the largest whole number of pixels it can (the room only
  // ever grows more slowly than the help does).
  const absorbableGrowth = (before, grown) => {
    // Whole-pixel scrolling may leave a fraction of a pixel.
    if (scrollRoomAt(before + grown) + 1 >= grown) return grown;
    let low = 0;
    let high = Math.floor(grown);
    while (low < high) {
      const mid = Math.ceil((low + high) / 2);
      if (scrollRoomAt(before + mid) >= mid) low = mid;
      else high = mid - 1;
    }
    return low;
  };
  // Holds the current topic's panel so the help is `height` tall.
  const holdPanelTo = (height) => {
    const panel = helpPanels.get(shownTopic);
    for (let tries = 0; tries < 2; tries += 1) {
      const excess = helpBody.getBoundingClientRect().height - height;
      if (excess <= 0.5) return;
      const panelHeight = panel.getBoundingClientRect().height;
      panel.setAttribute('data-held', '');
      panel.style.setProperty('max-height', `${Math.max(0, panelHeight - excess)}px`);
      heldPanel = panel;
    }
  };
  const restTopic = () => {
    if (pressed) {
      topicHeld = true;
      return;
    }
    // Only a pointer that speaks for the source holds the strip's height.
    const led = Boolean(pointer && pointerArmed && !helpBody.hidden && view);
    const before = led ? helpBody.getBoundingClientRect().height : 0;
    if (led && before > helpFloor) {
      helpFloor = before;
      helpBody.style.setProperty('min-height', `${before}px`);
    }
    // Each topic is first laid out at its own height.
    releasePanelHold();
    const control = hoverTopic ?? focusTopic;
    if (control) {
      showTopic(control);
      return;
    }
    const source = sourceHover ?? caretContext;
    showTopic(source ? source.topic : chosenTopic, source ? source.detail : '');
    if (!led) return;
    const grown = helpBody.getBoundingClientRect().height - before;
    if (grown <= 0.5) return;
    const allowed = absorbableGrowth(before, grown);
    if (allowed < grown) holdPanelTo(before + allowed);
  };
  const topicFor = (target) => target?.closest?.('[data-notes-help]')?.dataset.notesHelp ?? null;
  showTopic(chosenTopic);
  const helpOpen = () => !helpBody.hidden;

  // ── The source's context: under the pointer and at the caret ──
  // One pointer listener on the editor's scroller, read at most once a frame;
  // the parse is CodeMirror's own, never redone here.
  let pointer = null;
  let pointerFrame = 0;
  let lastHover = { state: null, index: -1, context: null };
  // The pointer has gone from the source into the help to read the topic it
  // brought (UX-WP01-F6-F3): that topic stays, at its own height, while the
  // pointer is in the help (or crossing the source's frame to it). Returning
  // to the source, a toolbar control, keys or typing, a chosen topic,
  // collapsing, a new baseline, or leaving for anywhere else ends it.
  let sourceRetained = false;
  // The pointer speaks for the source only while armed. Choosing a topic, or
  // using the source other than with the pointer (keys, typing), holds it: a
  // pointer resting where it was then (where a closed menu was, or over text
  // the caret has left) is no new interaction. It counts again once it moves
  // 4px from that point, or at once on entering the source afresh. Only a
  // pointer movement arms it: scrolling, parsing and view updates never do.
  let pointerArmed = true;
  // Where the pointer was when held (null: nowhere known in the editor).
  let pointerHeldAt = null;
  // The pointer's last position anywhere in the editor (toolbar, help, picker, source).
  let lastPoint = null;
  // Where the pointer rested in the source when the help last resized and
  // moved the source under it (null: it has moved since, or no resize).
  let shiftedAt = null;
  const sameContext = (a, b) => a === b || (a && b && a.topic === b.topic && a.detail === b.detail);
  // The character under the pointer (never one only nearest to it), or a line
  // of a fenced block, whose shaded lines read as one block.
  const indexAtPointer = ({ x, y }) => {
    const box = view.contentDOM.getBoundingClientRect();
    if (x < box.left || x > box.right || y < box.top || y > box.bottom) return -1;
    const pos = view.posAtCoords({ x, y });
    if (pos === null) return -1;
    const { length } = view.state.doc;
    for (const index of [pos, pos - 1]) {
      if (index < 0 || index >= length) continue;
      const rect = view.coordsForChar(index);
      if (rect && x >= rect.left && x <= rect.right && y >= rect.top && y <= rect.bottom) return index;
    }
    const line = view.lineBlockAtHeight(y - view.documentTop);
    if (y < view.documentTop + line.top || y > view.documentTop + line.bottom) return -1;
    return markdownHelpContextAt(view.state, line.from)?.topic === 'codeBlock' ? line.from : -1;
  };
  const readPointer = () => {
    pointerFrame = 0;
    if (!view) return;
    // A frame queued before the pointer left for the help reads nothing.
    if (!pointer && sourceRetained) return;
    let next = null;
    if (pointer && pointerArmed && helpOpen()) {
      // The margin above the first line, between the text and the help,
      // points at nothing new: crossing it on the way to the help keeps the
      // topic the pointer brought (UX-WP01-F6-F3).
      if (pointer.y < view.documentTop) return;
      const index = indexAtPointer(pointer);
      if (lastHover.state === view.state && lastHover.index === index) next = lastHover.context;
      else {
        next = index < 0 ? null : markdownHelpContextAt(view.state, index);
        lastHover = { state: view.state, index, context: next };
      }
    }
    if (sameContext(next, sourceHover)) return;
    sourceHover = next;
    restTopic();
  };
  const schedulePointer = () => {
    if (!pointerFrame) pointerFrame = requestAnimationFrame(readPointer);
  };
  releases.push(() => {
    cancelAnimationFrame(pointerFrame);
    pointerFrame = 0;
  });
  const readCaret = () => {
    const next = caretLive && view ? caretHelpContext(view.state) : null;
    if (sameContext(next, caretContext)) return;
    caretContext = next;
    restTopic();
  };
  // Holds the pointer where it is now; a frame already queued then reads nothing.
  // The height the pointer held goes with it (UX-WP01-F6-F1, F6-F2): the
  // strip fits its topic again, and a held panel takes its own height.
  const holdPointer = () => {
    pointerArmed = false;
    pointerHeldAt = lastPoint;
    sourceRetained = false;
    sourceHover = null;
    cancelAnimationFrame(pointerFrame);
    pointerFrame = 0;
    releaseHelpFloor();
  };
  // Ends a retained topic: the help falls back to what else speaks for it.
  const endRetained = () => {
    if (!sourceRetained) return;
    sourceRetained = false;
    sourceHover = null;
    restTopic();
  };
  // A caret move or edit made other than with the pointer: keys, typing (IME
  // composition too), paste, Undo, formatting. A click or drag in the source
  // (select.pointer) and a drop are the pointer's own.
  const usedWithoutPointer = (update) => update.transactions.some((tr) => (tr.docChanged || tr.selection)
    && !tr.isUserEvent('select.pointer') && !tr.isUserEvent('input.drop'));
  // From the editor's update listener: a caret move or edit is a deliberate
  // use; a parse catching up refreshes what is shown but uses nothing.
  function sourceHelpUpdate(update) {
    if (update.selectionSet || update.docChanged) caretLive = true;
    // Typing ends CodeMirror's mouse selection, and so the gesture.
    if (pressed && update.transactions.some((tr) => tr.isUserEvent('input.type'))) endGesture();
    const hovered = sourceHover;
    if (usedWithoutPointer(update)) holdPointer();
    if (!helpOpen()) return;
    const parsed = syntaxTree(update.startState) !== syntaxTree(update.state);
    if (update.selectionSet || update.docChanged || parsed) readCaret();
    if (hovered && !sourceHover) restTopic();
    if (pointer && (update.docChanged || parsed
      || (!shiftedAt && (update.geometryChanged || update.viewportChanged)))) schedulePointer();
  }
  // The topic chosen in the picker sets the source's context aside.
  const setSourceAside = () => {
    caretLive = false;
    caretContext = null;
    holdPointer();
  };

  // Expanding or collapsing moves the source as much as the help's height, so
  // it too waits for a selection gesture to end (UX-WP01-F6-F5): only the last
  // state asked for is applied, and aria-expanded tells what is shown until then.
  const helpExpandedNow = () => helpToggle.getAttribute('aria-expanded') === 'true';
  const setHelpExpanded = (expanded) => {
    if (pressed) {
      expandHeld = expanded === helpExpandedNow() ? null : expanded;
      return;
    }
    expandHeld = null;
    helpToggle.setAttribute('aria-expanded', String(expanded));
    clearHelpFloor();
    helpBody.hidden = !expanded;
    keepLabel.hidden = !expanded;
    help.classList.toggle('notes-cm-help--collapsed', !expanded);
    if (!view) return;
    // Collapsed help reads nothing; opened, it shows the context as it is now.
    sourceRetained = false;
    sourceHover = null;
    if (expanded) {
      caretContext = null;
      readCaret();
      if (pointer) schedulePointer();
    } else caretContext = null;
    restTopic();
  };
  setHelpExpanded(keepOpen.checked);
  listen(helpToggle, 'click', () => {
    setHelpExpanded(!(expandHeld ?? helpExpandedNow()));
  });
  listen(keepOpen, 'change', () => {
    writeKeepHelpOpen(keepOpen.checked);
  });
  // The dropdown's own (capture-phase) handler has checked the chosen radio,
  // updated its summary and closed it.
  listen(pickerPanel, 'change', (event) => {
    const topic = event.target?.value;
    if (!helpPanels.has(topic)) return;
    chosenTopic = topic;
    setSourceAside();
    restTopic();
    pickerSummary.removeAttribute('title');
  });

  // Styled tooltips: one at a time, for the control most recently pointed to
  // or keyboard-focused (falling back to the other while it still is). Each is
  // placed where its visible scroll area shows it: above its control, else
  // below it within the toolbar and help (never over the source), else beside
  // it. None shows while a menu is open, and Escape dismisses a visible one
  // until the next new hover or focus; only then is Escape kept from the dialog.
  const TIP_PLACEMENTS = ['notes-cm-tip--start', 'notes-cm-tip--end', 'notes-cm-tip--below', 'notes-cm-tip--side-start', 'notes-cm-tip--side-end'];
  let hoveredControl = null;
  let focusedControl = null;
  let recentTip = 'hover';
  let tipDismissed = false;
  let activeTip = null;
  let measure = null;
  // The tooltip's size, from its text in its own font (a pseudo-element's box
  // cannot be measured), within its styled maximum width.
  const tooltipSize = (control) => {
    const tip = globalThis.getComputedStyle(control, '::after');
    const sum = (keys) => keys.reduce((total, key) => total + (parseFloat(tip[key]) || 0), 0);
    const frameX = sum(['paddingLeft', 'paddingRight', 'borderLeftWidth', 'borderRightWidth']);
    const frameY = sum(['paddingTop', 'paddingBottom', 'borderTopWidth', 'borderBottomWidth']);
    const fontSize = parseFloat(tip.fontSize) || 14;
    const lineHeight = parseFloat(tip.lineHeight) || fontSize * 1.35;
    measure ??= document.createElement('canvas').getContext('2d');
    if (!measure) return { width: 0, height: lineHeight + frameY };
    measure.font = `${tip.fontWeight} ${tip.fontSize} ${tip.fontFamily}`;
    const text = measure.measureText(control.dataset.tooltip || '').width;
    const max = parseFloat(tip.maxWidth);
    const wraps = Number.isFinite(max) && text + frameX > max;
    return {
      width: wraps ? max : text + frameX,
      height: (wraps ? Math.ceil(text / Math.max(1, max - frameX)) : 1) * lineHeight + frameY,
    };
  };
  // The part of the viewport the toolbar's clipping ancestors leave visible.
  const visibleBounds = () => {
    const page = document.documentElement;
    const bounds = { top: 0, left: 0, bottom: page.clientHeight, right: page.clientWidth };
    for (let node = toolbar.parentElement; node && node !== document.body && node !== page; node = node.parentElement) {
      const style = globalThis.getComputedStyle(node);
      if (style.overflowX === 'visible' && style.overflowY === 'visible') continue;
      const box = node.getBoundingClientRect();
      const top = box.top + node.clientTop;
      const left = box.left + node.clientLeft;
      bounds.top = Math.max(bounds.top, top);
      bounds.left = Math.max(bounds.left, left);
      bounds.bottom = Math.min(bounds.bottom, top + node.clientHeight);
      bounds.right = Math.min(bounds.right, left + node.clientWidth);
    }
    return bounds;
  };
  const placeTooltip = (control) => {
    const bounds = visibleBounds();
    const bar = toolbar.getBoundingClientRect();
    const left = Math.max(bar.left, bounds.left);
    const right = Math.min(bar.right, bounds.right);
    const box = control.getBoundingClientRect();
    const { width, height } = tooltipSize(control);
    const gap = parseFloat(globalThis.getComputedStyle(toolbar).rowGap) || 4;
    // Below its control a tooltip may cover toolbar rows and help, never the source.
    const floor = Math.min(bounds.bottom, host.getBoundingClientRect().top);
    const above = box.top - gap - height >= bounds.top;
    const placement = [];
    if (above || box.bottom + gap + height <= floor) {
      if (!above) placement.push('notes-cm-tip--below');
      const center = (box.left + box.right) / 2;
      if (center - width / 2 < left) placement.push('notes-cm-tip--start');
      else if (center + width / 2 > right) placement.push('notes-cm-tip--end');
    } else {
      const roomEnd = right - box.right - gap;
      placement.push(roomEnd >= width || roomEnd >= box.left - gap - left ? 'notes-cm-tip--side-end' : 'notes-cm-tip--side-start');
    }
    for (const name of TIP_PLACEMENTS) control.classList.toggle(name, placement.includes(name));
  };
  const showTooltip = () => {
    const [first, second] = recentTip === 'focus' ? [focusedControl, hoveredControl] : [hoveredControl, focusedControl];
    const next = tipDismissed ? null : first ?? second;
    if (next) placeTooltip(next);
    if (next === activeTip) return;
    activeTip?.classList.remove('notes-cm-tip--active');
    activeTip = next;
    activeTip?.classList.add('notes-cm-tip--active');
  };
  const controlFor = (target) => target?.closest?.('.notes-cm-button') ?? null;
  const fromTouch = (event) => event.pointerType === 'touch';
  listen(toolbar, 'pointerover', (event) => {
    // A tap is an action, never a hover: touch reads help through the picker.
    if (fromTouch(event)) return;
    const control = controlFor(event.target);
    if (control !== hoveredControl) {
      hoveredControl = control;
      if (control) {
        recentTip = 'hover';
        tipDismissed = false;
      }
      showTooltip();
    }
    // A control's topic comes first in restTopic, which waits for a selection
    // gesture crossing the toolbar to end (UX-WP01-F6-F4).
    hoverTopic = topicFor(event.target);
    restTopic();
  });
  listen(toolbar, 'pointerleave', (event) => {
    if (fromTouch(event)) return;
    hoveredControl = null;
    showTooltip();
    hoverTopic = null;
    restTopic();
  });
  listen(toolbar, 'focusin', (event) => {
    const control = controlFor(event.target);
    // Only keyboard focus shows a tooltip, as :focus-visible does.
    focusedControl = control?.matches(':focus-visible') ? control : null;
    if (focusedControl) {
      recentTip = 'focus';
      tipDismissed = false;
    }
    showTooltip();
    focusTopic = topicFor(event.target);
    restTopic();
  });
  listen(toolbar, 'focusout', (event) => {
    if (toolbar.contains(event.relatedTarget)) return;
    focusedControl = null;
    showTooltip();
    focusTopic = null;
    restTopic();
  });
  // Escape from anywhere in the editor (the source's keys reach the wrapper
  // from the shadow root) first dismisses a visible tooltip, before the source
  // sees it, so its selection stays. An open menu or form, and the source's
  // search panel, keep their own Escape; the help strip is no popup.
  listen(wrapper, 'keydown', (event) => {
    if (event.key !== 'Escape' || event.defaultPrevented || event.isComposing || !activeTip || openPopup) return;
    // The search and Go to Line panels keep their own Escape (WP03B-1).
    if (host.contains(event.target) && view && (searchPanelOpen(view.state) || gotoLineOpen)) return;
    event.preventDefault();
    event.stopPropagation();
    tipDismissed = true;
    showTooltip();
  }, true);
  // Go to Line's entry is checked before CodeMirror reads it (WP03B-1): text
  // that names no line (empty, or not a line number) keeps the panel open,
  // marked invalid, and says what it takes, where CodeMirror alone would
  // close it silently or, empty, go to the current line's start. A line
  // past either end goes to the first or last line, as CodeMirror does, and
  // says so. Spaces around the entry are dropped.
  // A line it can go to is gone to here (WP03B-1-F1), from the source as it
  // is now: CodeMirror's own command would read the caret and lines the
  // panel opened on, which the writer may have changed since. One state
  // gives the check, the place, the move and what is said; CodeMirror's
  // handler never sees the entry, and the panel closes as its × closes it.
  // The move is a caret move like CodeMirror's: no change, no Undo step.
  const checkGotoLine = (event, form) => {
    const input = form?.elements?.line;
    if (!input || !view) return;
    event.preventDefault();
    event.stopPropagation();
    input.value = input.value.trim();
    const { state } = view;
    const found = gotoLineTarget(state, input.value);
    if (!found) {
      input.setAttribute('aria-invalid', 'true');
      gotoLineInvalid = `Enter a line number from 1 to ${state.doc.lines}, such as 12 or 12:4.`;
      say(gotoLineInvalid);
      input.select();
      return;
    }
    input.removeAttribute('aria-invalid');
    gotoLineInvalid = null;
    view.dispatch({
      selection: EditorSelection.cursor(found.pos),
      effects: EditorView.scrollIntoView(found.pos, { y: 'center' }),
    });
    say(found.clamped
      ? `There is no line ${found.line}; the note has ${found.lines} ${found.lines === 1 ? 'line' : 'lines'}. Moved to line ${found.target}.`
      : '');
    closeGotoLine(form.closest('.cm-goto-line'));
  };
  // Only the panel's form: its × button closes it as CodeMirror's own.
  const gotoLineForm = (target) => target?.closest?.('.cm-goto-line form') ?? null;
  // An Enter during an IME composition is the composition's (WP03B-1-F2): it
  // confirms the text and goes no further, so CodeMirror's form, which reads
  // any Enter as submitting the panel it opened on, never sees it. Its default
  // stays, so the input method confirms as ever; the panel stays open and
  // nothing moves. The next, ordinary Enter goes to the line as above.
  // That Enter's keypress (still composing) would make the form's implicit
  // submission in the same task; the submission, not the key, is turned
  // down, for the task of each composing keydown or keypress. It is that
  // form's alone (WP03B-1-F3): a panel that replaces it submits as ever.
  listen(mount, 'keydown', (event) => {
    const owner = gotoLineEnterOwner(event);
    if (!owner) return;
    const form = gotoLineForm(event.target);
    if (!form) return;
    if (owner === 'composition') {
      event.stopPropagation();
      compositionHolds.hold(form);
      return;
    }
    checkGotoLine(event, form);
  }, true);
  listen(mount, 'keypress', (event) => {
    if (gotoLineEnterOwner(event) !== 'composition') return;
    const form = gotoLineForm(event.target);
    if (form) compositionHolds.hold(form);
  }, true);
  listen(mount, 'submit', (event) => {
    const form = gotoLineForm(event.target);
    if (!form) return;
    if (compositionHolds.holds(form)) {
      event.preventDefault();
      event.stopPropagation();
      return;
    }
    checkGotoLine(event, form);
  }, true);
  listen(mount, 'input', (event) => {
    if (!event.target?.closest?.('.cm-goto-line')) return;
    event.target.removeAttribute('aria-invalid');
    clearGotoLineInvalid();
  });
  // Escape from anywhere in the panel (its entry, Go or ×) is the panel's
  // alone (WP03B-1-F1): it closes the panel and goes no further, so the
  // Notes dialog neither closes nor asks to discard. CodeMirror's own form
  // handler sees no Escape from × (outside its form); this one takes all
  // three alike. An IME composition's Escape in its field is the
  // composition's, as in the source (below): CodeMirror's form, which reads
  // any Escape as closing, never sees it, its default stays, and the dialog
  // takes no close request for it.
  listen(mount, 'keydown', (event) => {
    if (event.key !== 'Escape' || event.defaultPrevented) return;
    const panel = event.target?.closest?.('.cm-goto-line');
    if (!panel) return;
    if (event.isComposing) {
      event.stopPropagation();
      const dialog = host.closest('dialog');
      if (dialog) holdCloseRequests(dialog);
      return;
    }
    event.preventDefault();
    event.stopPropagation();
    closeGotoLine(panel);
  }, true);
  // Focus arriving in the panel brings it into view (WP03B-1-F1).
  listen(mount, 'focusin', (event) => {
    if (event.target?.closest?.('.cm-goto-line')) revealGotoLine();
  });
  // A visible tooltip keeps its placement as the dialog scrolls.
  listen(document, 'scroll', () => {
    if (activeTip) placeTooltip(activeTip);
  }, { capture: true, passive: true });

  function refreshToolbar() {
    if (!view) return;
    const { state } = view;
    undoButton.disabled = undoDepth(state) === 0;
    redoButton.disabled = redoDepth(state) === 0;
    tableEditButton.disabled = !tableAt(state);
    const panelOpen = searchPanelOpen(state);
    searchButton.setAttribute('aria-pressed', String(panelOpen));
    const formats = inlineFormatStates(state);
    for (const [format, button] of Object.entries(formatButtons)) {
      const pressed = PRESSED_STATES[formats[format]];
      if (button.getAttribute('aria-pressed') !== pressed) button.setAttribute('aria-pressed', pressed);
    }
    const blocks = blockFormatStates(state);
    for (const [format, button] of Object.entries(blockButtons)) {
      const pressed = PRESSED_STATES[blocks[format]];
      if (button.getAttribute('aria-pressed') !== pressed) button.setAttribute('aria-pressed', pressed);
    }
    // The heading menu marks the level every selected line has (Paragraph for
    // text) as its current item; when lines disagree, no item is current and
    // each level some of them have is marked mixed. Every level, 1–6, is one
    // of its items (WP03B-1). Code marks nothing.
    heading.entries.forEach((entry, index) => {
      const { level } = HEADING_ITEMS[index];
      const current = !blocks.headingMixed && blocks.heading === level;
      const mixed = blocks.headingMixed && blocks.headingLevels.includes(level);
      if (current) entry.setAttribute('aria-current', 'true');
      else entry.removeAttribute('aria-current');
      if (mixed) {
        entry.dataset.notesState = 'mixed';
        entry.setAttribute('aria-description', 'Some selected lines');
      } else {
        delete entry.dataset.notesState;
        entry.removeAttribute('aria-description');
      }
    });
    // The Code block menu marks the option every selected code block already
    // is (Plain text for none), from the published parse; blocks that differ
    // mark each option some of them are as mixed (UX-WP02-C).
    const code = codeLanguageStates(state);
    const fence = code.mainFence?.safe ? code.mainFence : null;
    const codeLabel = fence ? `Code block language (${fence.language || 'none'})` : 'Code block';
    if (codeBlock.button.getAttribute('aria-label') !== codeLabel) codeBlock.button.setAttribute('aria-label', codeLabel);
    codeBlock.button.dataset.tooltip = fence ? `Code block (language: ${fence.language || 'none'})` : 'Code block';
    const codeMixed = code.mixed;
    let codeNoteText = '';
    if (code.unsafe) {
      codeNoteText = code.blocks > 1 ? 'Some selected code blocks cannot be changed here' : 'This code block’s fence cannot be changed here';
    } else if (code.others.length > 0) {
      const names = code.others.join(', ');
      codeNoteText = codeMixed ? `Some selected code blocks: ${names} (not highlighted)` : `Current language: ${names} (not highlighted)`;
    }
    if (codeNote.textContent !== codeNoteText) codeNote.textContent = codeNoteText;
    codeNote.hidden = !codeNoteText;
    codeBlock.entries.forEach((entry, index) => {
      const { language } = CODE_ITEMS[index];
      const current = code.current === language;
      const mixed = codeMixed && code.options.includes(language);
      if (current) entry.setAttribute('aria-current', 'true');
      else entry.removeAttribute('aria-current');
      if (mixed) {
        entry.dataset.notesState = 'mixed';
        entry.setAttribute('aria-description', 'Some selected code blocks');
      } else {
        delete entry.dataset.notesState;
        entry.removeAttribute('aria-description');
      }
    });
    if (!rovingButton || rovingButton.disabled) setRoving(toolbarControls()[0]);
  }

  try {
    view = new EditorView({ state: createState(textarea.value), parent: mount, root });
  } catch (error) {
    releases.splice(0).forEach((release) => release());
    root.replaceChildren();
    throw error;
  }

  wrapper.classList.add('notes-editor--codemirror');
  host.classList.add('notes-editor-host--codemirror');
  // The visible label names the hidden textarea, and no id reference crosses
  // into the shadow root: the host is the labelled group around the textbox,
  // which carries the label's text, and the label moves focus to it.
  host.setAttribute('role', 'group');
  wrapper.insertBefore(toolbar, host);
  wrapper.insertBefore(help, host);
  host.after(status);
  syncPicker();
  // The source's help listeners, on the editor's own scroller in its shadow
  // root. A touch is a tap, never a hover: touch reads help from the caret.
  const pointerFromTouch = (event) => event.pointerType === 'touch';
  // Where the pointer may be on its way from the source to the help, still
  // reading it: the help itself, or the source's own frame around its scroller
  // (the host, or anything else in its shadow root).
  const towardHelp = (node) => Boolean(node) && (help.contains(node) || node === host || node.getRootNode?.() === root);
  // The source's pointer left while a press began there was still held: a
  // click or drag selection still reads the text under the pointer wherever it
  // goes, so the height it held stays until the gesture ends (UX-WP01-F6-F3).
  let leftWhilePressed = false;
  listen(view.scrollDOM, 'pointermove', (event) => {
    if (pointerFromTouch(event)) return;
    // Back in the source: it speaks for itself again.
    sourceRetained = false;
    leftWhilePressed = false;
    pointer = { x: event.clientX, y: event.clientY };
    // A pointer that has not moved since the help resized is where it was.
    if (shiftedAt && pointer.x === shiftedAt.x && pointer.y === shiftedAt.y) return;
    shiftedAt = null;
    if (!pointerArmed && (!pointerHeldAt
      || Math.hypot(pointer.x - pointerHeldAt.x, pointer.y - pointerHeldAt.y) >= 4)) pointerArmed = true;
    if (helpOpen()) schedulePointer();
  }, { passive: true });
  listen(view.scrollDOM, 'pointerleave', (event) => {
    if (pointerFromTouch(event)) return;
    pointer = null;
    shiftedAt = null;
    // Having left, the pointer's next entry is a fresh one.
    pointerHeldAt = null;
    if (pressed) {
      // Not the gesture's end: the held height waits for its release.
      leftWhilePressed = true;
      if (helpOpen()) schedulePointer();
      return;
    }
    // Leaving for the help keeps the topic the pointer brought, now free to
    // take its own height: nothing the pointer reads moves under it.
    if (helpOpen() && sourceHover && pointerArmed && towardHelp(event.relatedTarget)) {
      sourceRetained = true;
      cancelAnimationFrame(pointerFrame);
      pointerFrame = 0;
      releaseHelpFloor();
      restTopic();
      return;
    }
    releaseHelpFloor();
    if (helpOpen()) schedulePointer();
  });
  // Where the pointer is in the editor, read when the pointer is held.
  const notePoint = (event) => {
    if (!pointerFromTouch(event)) lastPoint = { x: event.clientX, y: event.clientY };
  };
  listen(wrapper, 'pointermove', notePoint, { passive: true });
  listen(wrapper, 'pointerdown', notePoint, { passive: true });
  listen(wrapper, 'pointerleave', (event) => {
    if (pointerFromTouch(event)) return;
    lastPoint = null;
    pointerHeldAt = null;
    endRetained();
  });
  // A retained topic lasts only while the pointer is in the help or crossing
  // to it; anywhere else in the editor (the toolbar, the status line) ends it.
  // The editor's own edge (the wrapper itself) is only passed over.
  listen(wrapper, 'pointerover', (event) => {
    if (!sourceRetained || pointerFromTouch(event)) return;
    if (event.target === wrapper || towardHelp(event.target)) return;
    endRetained();
  });
  // A toolbar control keyboard-focused takes over from it too.
  listen(toolbar, 'focusin', endRetained);
  releases.push(() => { sourceRetained = false; });
  // The editor's own scrolling moves other text under a resting pointer.
  listen(view.scrollDOM, 'scroll', () => {
    if (pointer && !shiftedAt && helpOpen()) schedulePointer();
  }, { passive: true });
  // The wheel is the writer's own scrolling: what it brings under the pointer counts.
  listen(view.scrollDOM, 'wheel', () => { shiftedAt = null; }, { passive: true });
  // Focusing the source uses it, as moving its caret does.
  listen(host, 'focusin', () => {
    if (caretLive) return;
    caretLive = true;
    if (helpOpen()) readCaret();
  });

  // ── Entering the source brings the editor up (UX-WP01-F6) ──
  // Focus arriving in the source from outside it (a click, a tap, Tab, the
  // Content label) scrolls the dialog's scrolling body so the editor's frame
  // sits at its top, giving the writing area the room in view. Only entry
  // counts: clicks, drags and typing in a source that already has focus never
  // scroll, nor does the window regaining focus. A press waits for its release,
  // so a click or drag selection is made where it was aimed before anything
  // moves; the scroll never takes focus, and it stops short of moving the
  // caret's line out of view.
  const ENTRY_MARGIN = 6;
  let entered = false;
  let entryPending = false;
  let entryFrame = 0;
  const scrollRegion = () => {
    for (let node = wrapper.parentElement; node && node !== document.body; node = node.parentElement) {
      const { overflowY } = getComputedStyle(node);
      if ((overflowY === 'auto' || overflowY === 'scroll') && node.scrollHeight > node.clientHeight + 1) return node;
    }
    return null;
  };
  // The region's visible band, and the scroll that keeps a focused Go to
  // Line panel inside it (WP03B-1-F1): the panel, below the source, wins
  // over everything else asked of the scroll.
  const regionBand = (region) => {
    const area = region.getBoundingClientRect();
    // Room above the toolbar for one line of a toolbar tooltip, which then
    // shows above its control rather than over the help strip below it.
    const sample = toolbar.querySelector('.notes-cm-button[data-tooltip]');
    const tipRoom = sample ? tooltipSize(sample).height + (parseFloat(getComputedStyle(toolbar).rowGap) || 4) + 2 : 0;
    return {
      top: area.top + region.clientTop + Math.max(ENTRY_MARGIN, Math.ceil(tipRoom)),
      bottom: area.top + region.clientTop + region.clientHeight - ENTRY_MARGIN,
    };
  };
  const focusedGotoLine = () => {
    const panel = gotoLinePanel();
    return panel && panel.dom.contains(root.activeElement) ? panel.dom : null;
  };
  const keepPanel = (offset, panel, { top, bottom }) => {
    if (!panel) return offset;
    const rect = panel.getBoundingClientRect();
    let kept = offset;
    if (rect.bottom - kept > bottom) kept = rect.bottom - bottom;
    if (rect.top - kept < top) kept = rect.top - top;
    return kept;
  };
  // A panel's reveal keeps its scroll while it runs (WP03B-1-F2), to settle
  // it when the panel closes; any other scroll of this editor's replaces it.
  const revealScroll = createRevealScroll();
  const scrollRegionBy = (region, offset, { panel = false } = {}) => {
    const reduce = window.matchMedia?.('(prefers-reduced-motion: reduce)').matches;
    revealScroll.begin(region, { smooth: panel && !reduce });
    region.scrollBy({ top: offset, behavior: reduce ? 'auto' : 'smooth' });
    // The text now under a resting pointer was not pointed at.
    if (pointer) shiftedAt = { ...pointer };
  };
  const bringEditorUp = () => {
    entryFrame = 0;
    if (!view || !entered) return;
    const region = scrollRegion();
    if (!region) return;
    const band = regionBand(region);
    const { top, bottom } = band;
    let offset = wrapper.getBoundingClientRect().top - top;
    // The caret's line stays in view, wherever the click put it.
    const caret = view.coordsAtPos(view.state.selection.main.head);
    if (caret) offset = offset > 0 ? Math.min(offset, caret.top - top) : Math.max(offset, caret.bottom - bottom);
    offset = keepPanel(offset, focusedGotoLine(), band);
    if (Math.abs(offset) < 8) return;
    scrollRegionBy(region, offset);
  };
  // Go to Line, taking focus (from the toolbar, its shortcut or again while
  // open), is scrolled into view only as far as it needs: one already in
  // view stays put. Focus entering the source from outside it scrolls once,
  // for both (bringEditorUp keeps the panel in view).
  let revealFrame = 0;
  const showGotoLine = () => {
    revealFrame = 0;
    if (!view || entryFrame) return;
    const panel = focusedGotoLine();
    const region = panel && scrollRegion();
    if (!region) return;
    const offset = keepPanel(0, panel, regionBand(region));
    if (Math.abs(offset) >= 1) scrollRegionBy(region, offset, { panel: true });
  };
  revealGotoLine = () => {
    cancelAnimationFrame(revealFrame);
    revealFrame = requestAnimationFrame(showGotoLine);
  };
  // A panel that closes, or goes with its state or its editor, takes its
  // reveal with it (WP03B-1-F2): one still waiting for its frame never
  // starts, and one under way stops where it is rather than carrying the
  // dialog on to where the panel was. A newer reveal has already replaced
  // it, and the writer's own scroll or another of the editor's has ended
  // it, so those run on.
  cancelReveal = () => {
    cancelAnimationFrame(revealFrame);
    revealFrame = 0;
    revealScroll.settle();
  };
  releases.push(() => cancelReveal());
  const queueEntry = () => {
    entryPending = false;
    cancelAnimationFrame(entryFrame);
    entryFrame = requestAnimationFrame(bringEditorUp);
  };
  releases.push(() => cancelAnimationFrame(entryFrame));
  listen(host, 'pointerdown', (event) => {
    if (!event.isPrimary) return;
    if (pressed && event.pointerId !== pressedBy) return;
    pressed = true;
    pressedBy = event.pointerId;
  });
  // After the release, once CodeMirror has finished its selection on mouseup
  // (dispatched after pointerup): the held topic, then the entry scroll.
  let releaseFrame = 0;
  const afterRelease = () => {
    releaseFrame = 0;
    if (!view) return;
    // A gesture that left the source ends: released outside it, the height its
    // pointer held goes as leaving would have let it (UX-WP01-F6-F3); released
    // back inside, the pointer still speaks for the source and keeps it.
    // A new press since its end has a gesture of its own, which holds them all.
    if (pressed) return;
    if (leftWhilePressed) {
      leftWhilePressed = false;
      if (!pointer) releaseHelpFloor();
    }
    // The help expanded or collapsed during the gesture: its last request,
    // which also fits the help to the topic that then speaks for it.
    if (expandHeld !== null) {
      topicHeld = false;
      setHelpExpanded(expandHeld);
    }
    // Keys, or a new baseline, used during the gesture: the height goes now.
    if (floorReleaseHeld) clearHelpFloor();
    if (topicHeld) {
      topicHeld = false;
      restTopic();
    }
    if (entryPending) {
      entryPending = false;
      bringEditorUp();
    }
  };
  releases.push(() => cancelAnimationFrame(releaseFrame));
  const endGesture = () => {
    if (!pressed) return;
    pressed = false;
    pressedBy = null;
    if (!releaseFrame) releaseFrame = requestAnimationFrame(afterRelease);
  };
  // The gesture ends where CodeMirror's mouse selection does (UX-WP01-F6-F4):
  // on the release (pointerup comes just before CodeMirror's own mouseup, and
  // a mouseup alone ends it as it ends CodeMirror's), on the first movement
  // seen with no button down (a release the page never saw), or on typing.
  // The window losing focus ends neither: CodeMirror goes on selecting, and
  // scrolling to follow the pointer, until one of those comes.
  // A cancelled pointer (UX-WP01-F6-F5) ends only a touch press, which
  // CodeMirror never makes a mouse selection of. A mouse or pen press is
  // CodeMirror's mouse selection, which a pointercancel does not end: it goes
  // on following mouse events until one of the endings above.
  // Another pointer's release or cancellation (a touch beside the pressed
  // mouse, UX-WP01-F6-F6) ends nothing; the mouse endings stay as they are.
  const endPress = (event) => {
    if (event.pointerId === pressedBy) endGesture();
  };
  listen(document, 'pointerup', endPress, true);
  listen(document, 'pointercancel', (event) => {
    if (event.pointerType === 'touch') endPress(event);
  }, true);
  listen(document, 'mouseup', endGesture, true);
  listen(document, 'mousemove', (event) => {
    if (event.buttons === 0) endGesture();
  }, { capture: true, passive: true });
  releases.push(() => {
    pressed = false;
    pressedBy = null;
    topicHeld = false;
    floorReleaseHeld = false;
    expandHeld = null;
    leftWhilePressed = false;
  });
  listen(host, 'focusin', () => {
    if (entered) return;
    entered = true;
    if (pressed) entryPending = true;
    else queueEntry();
  });
  listen(host, 'focusout', () => {
    setTimeout(() => {
      // Focus kept by the source while the window is away still counts as in it.
      if (view && document.activeElement === host) return;
      entered = false;
      entryPending = false;
    });
  });
  // The open help strip takes its height from the editor's, so collapsing it
  // gives that height back to the writing area (set through the CSSOM).
  // The strip fits the topic shown (UX-WP01-F6), so a new topic moves the
  // source's top edge. Where the note can scroll, the source scrolls by the
  // same amount so its text stays where it is on screen (never hiding the
  // focused caret's line under the strip). Where it cannot, a topic the
  // pointer brought is held to what it can (restTopic); otherwise the text
  // moves (the pointer's authority having ended): the text
  // then under a resting pointer was not pointed at, so the pointer
  // is read again only once it moves (or the wheel scrolls), never from the
  // resize itself, which would otherwise feed back into the topic.
  if (typeof ResizeObserver === 'function') {
    let helpHeight = -1;
    const helpSize = new ResizeObserver(() => {
      // Exact (fractional) height, so the frame's end never drifts by a pixel.
      const next = helpBody.hidden ? 0 : helpBody.getBoundingClientRect().height;
      if (next === helpHeight) return;
      const delta = helpHeight > 0 && next > 0 && view ? next - helpHeight : 0;
      // Laid out already with the strip's new height: the text has moved by
      // delta, and the caret's line with it, relative to nothing in the source.
      const keep = delta > 0 ? Math.min(delta, caretScrollLimit()) : delta;
      const change = helpHeight >= 0 ? next - helpHeight : 0;
      helpHeight = next;
      wrapper.style.setProperty('--notes-cm-help-height', `${next}px`);
      let kept = 0;
      if (keep) {
        const before = view.scrollDOM.scrollTop;
        view.scrollDOM.scrollTop = before + keep;
        kept = view.scrollDOM.scrollTop - before;
      }
      if (pointer && Math.abs(change - kept) > 0.5) shiftedAt = { ...pointer };
      // M3-QA-F1: where open panels set the editor's height, the help's
      // change moves a focused Go to line, which is shown again as needed.
      if (change) revealGotoLine();
    });
    helpSize.observe(helpBody);
    releases.push(() => {
      helpSize.disconnect();
      wrapper.style.removeProperty('--notes-cm-help-height');
    });
  }
  // M3-QA-F1 (E06): CodeMirror's own panels (Find and replace, Go to line)
  // open inside the host, above or below the source. Their height is given to
  // the stylesheet, which keeps the editor's minimum writing area for the
  // source itself, so open panels and open help together never squeeze the
  // source to nothing; the dialog's body scrolls instead (set through the CSSOM).
  if (typeof ResizeObserver === 'function') {
    let panelsHeight = -1;
    const panelsNow = () => [...view.dom.children].filter((node) => node.classList.contains('cm-panels'));
    let observed = [];
    const measurePanels = () => {
      const next = observed.reduce((total, node) => total + (node.isConnected ? node.getBoundingClientRect().height : 0), 0);
      if (next === panelsHeight) return;
      panelsHeight = next;
      if (next > 0) wrapper.style.setProperty('--notes-cm-panels-height', `${next}px`);
      else wrapper.style.removeProperty('--notes-cm-panels-height');
      // The editor grew or shrank by it: a focused Go to line is shown again,
      // as far as it now needs (nothing, if it is still in view).
      revealGotoLine();
    };
    const panelsSize = new ResizeObserver(measurePanels);
    panelsUpdate = () => {
      const current = panelsNow();
      if (current.length === observed.length && current.every((node, index) => node === observed[index])) return;
      for (const node of observed) if (!current.includes(node)) panelsSize.unobserve(node);
      for (const node of current) if (!observed.includes(node)) panelsSize.observe(node);
      observed = current;
      measurePanels();
    };
    panelsUpdate();
    releases.push(() => {
      panelsSize.disconnect();
      panelsUpdate = () => {};
      wrapper.style.removeProperty('--notes-cm-panels-height');
    });
  }
  const label = textarea.id ? form.querySelector(`label[for="${CSS.escape(textarea.id)}"]`) : null;
  if (label) {
    listen(label, 'click', (event) => {
      event.preventDefault();
      view?.focus();
    });
  }
  // Tab and Shift+Tab leave the editor, as from the textarea. The dialog keeps
  // Tab inside itself by finding document.activeElement among its controls;
  // focus in the shadow root reads as the host, which is none of them, so a Tab
  // from the editor keeps its native order. The host never ends the dialog.
  // An Escape during an IME composition is the composition's: CodeMirror and
  // the input method have had it, and it goes no further, so the dialog neither
  // closes nor asks to discard. Nothing prevents its default, so the native
  // cancellation stays; that default would also make the modal dialog's close
  // request, and without user activation since the last one, a repeated
  // Escape's request cannot be cancelled. So for this keydown's task the
  // dialog takes no close requests at all (closedby="none"); its own policy,
  // absent or not, comes back on the next task unless it changed during the
  // hold. Repeated Escapes extend one hold, and destruction releases it at once.
  // Where closedby is unknown, only a cancelable close request is held.
  // Once the composition ends, Escape is ordinary again.
  let closeHold = null;
  const releaseCloseHold = () => {
    if (!closeHold) return;
    const { dialog, had, value, timer, hold } = closeHold;
    closeHold = null;
    clearTimeout(timer);
    if (hold) {
      dialog.removeEventListener('cancel', hold, { capture: true });
      return;
    }
    if (dialog.getAttribute('closedby') !== 'none') return;
    if (had) dialog.setAttribute('closedby', value);
    else dialog.removeAttribute('closedby');
  };
  const holdCloseRequests = (dialog) => {
    if (closeHold?.dialog !== dialog) {
      releaseCloseHold();
      closeHold = { dialog, had: dialog.hasAttribute('closedby'), value: dialog.getAttribute('closedby') };
      if ('closedBy' in dialog) {
        dialog.setAttribute('closedby', 'none');
      } else {
        closeHold.hold = (cancel) => {
          if (!cancel.cancelable) return;
          cancel.preventDefault();
          cancel.stopImmediatePropagation();
        };
        dialog.addEventListener('cancel', closeHold.hold, { capture: true });
      }
    }
    clearTimeout(closeHold.timer);
    closeHold.timer = setTimeout(releaseCloseHold);
  };
  releases.push(releaseCloseHold);
  listen(host, 'keydown', (event) => {
    if (event.key === 'Tab') {
      event.stopPropagation();
      return;
    }
    if (event.key !== 'Escape' || !event.isComposing) return;
    event.stopPropagation();
    const dialog = host.closest('dialog');
    if (dialog) holdCloseRequests(dialog);
  });
  refreshToolbar();

  return {
    view,
    // The document the writer sees, read at the moment it is asked for.
    getMarkdown: () => view.state.doc.toString(),
    // A restored baseline is a new start: what was discarded cannot be undone back.
    setMarkdown(value) {
      closePopup();
      // An open Go to Line panel goes with the old state (WP03B-1-F1); focus
      // it held comes back to the source, as closing it would bring it.
      const panel = gotoLinePanel();
      const panelFocus = Boolean(panel && panel.dom.contains(root.activeElement));
      gotoLineInvalid = null;
      cancelReveal();
      say('');
      view.setState(createState(String(value ?? '')));
      // The new state has no Go to Line panel (setState reports no update),
      // and no form a composing Enter held (WP03B-1-F3).
      gotoLineOpen = false;
      compositionHolds.releaseAll();
      if (panelFocus) view.focus();
      refreshToolbar();
      // A new start (UX-WP01-F6-F2): its caret is unused, and the pointer
      // speaks for none of it until it moves, so the height it held or
      // brought goes, and the help fits the topic it shows now.
      caretLive = false;
      caretContext = null;
      topicHeld = false;
      holdPointer();
      restTopic();
    },
    destroy() {
      if (!view) return;
      closePopup();
      gotoLineInvalid = null;
      // An open topic picker closes first, releasing its overlay placement.
      if (dropdown.open) {
        dropdown.open = false;
        updateAssetViewerFilterDisclosureState(dropdown);
      }
      releases.splice(0).forEach((release) => release());
      view.destroy();
      view = null;
      toolbar.remove();
      help.remove();
      status.remove();
      root.replaceChildren();
      wrapper.classList.remove('notes-editor--codemirror');
      host.classList.remove('notes-editor-host--codemirror');
      host.removeAttribute('role');
    },
  };
}

export default createCodeMirrorNotesEditor;
