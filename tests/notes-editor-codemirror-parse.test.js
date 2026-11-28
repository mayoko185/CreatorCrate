// UX-WP02-A-F4: when Markdown's parse cannot finish in time, an inline
// formatting command cannot tell existing formatting from none, so it changes
// nothing: a removal never becomes another layer.
import { describe, expect, it, vi } from 'vitest';
import { EditorSelection, EditorState } from '@codemirror/state';
import { history, undoDepth } from '@codemirror/commands';
import { markdown, markdownLanguage } from '@codemirror/lang-markdown';

// After `finishes` whole-parse requests that complete, the next `misses` run
// out of time; later ones finish again. `finishes: 0` fails the first request
// (the source's parse); `finishes: 1` fails the one after it (UX-WP02-B-F5).
// `requests` counts every request. With `unavailable`, the published parse
// reads as reaching no position yet.
const parse = vi.hoisted(() => ({ finishes: 0, misses: 0, requests: 0, unavailable: false }));
vi.mock('@codemirror/language', async (importOriginal) => {
  const actual = await importOriginal();
  return {
    ...actual,
    ensureSyntaxTree: (...args) => {
      parse.requests += 1;
      if (parse.finishes > 0) {
        parse.finishes -= 1;
        return actual.ensureSyntaxTree(...args);
      }
      if (parse.misses > 0) {
        parse.misses -= 1;
        return null;
      }
      return actual.ensureSyntaxTree(...args);
    },
    syntaxTreeAvailable: (...args) => !parse.unavailable && actual.syntaxTreeAvailable(...args),
  };
});

const {
  blockFormatStates, codeLanguageStates, documentHeadings, insertLink, setCodeBlockLanguage, setHeading, toggleInlineMark, toggleList, toggleQuote,
} = await import('../src/static/client/notes-editor-codemirror.js');

describe('UX-WP02-A-F4: an unavailable parse declines the command', () => {
  for (const mark of ['**', '*', '~~', '`']) {
    it(`${mark}: an exact span is neither removed nor wrapped again`, () => {
      const doc = `${mark}abcd${mark} rest`;
      let state = EditorState.create({
        doc,
        selection: EditorSelection.single(0, mark.length * 2 + 4),
        extensions: [history(), markdown({ base: markdownLanguage })],
      });
      const before = state;
      const view = { get state() { return state; }, dispatch(spec) { state = state.update(spec).state; }, focus() {} };
      parse.misses = 1;
      toggleInlineMark(view, mark);
      parse.misses = 0;
      expect(state).toBe(before);
      expect(undoDepth(state)).toBe(0);
      // Once the parse is ready, the same command removes the span.
      toggleInlineMark(view, mark);
      expect(state.doc.toString()).toBe('abcd rest');
    });
  }
});

// UX-WP02-B: the heading, list and quote commands likewise decline without the
// whole parse (of the source, or of the result they check), so an existing
// heading, item or quote is never taken for none; the toolbar shows nothing
// it has not read.
describe('UX-WP02-B: an unavailable parse declines block commands', () => {
  const blockEditor = (doc, at) => {
    let state = EditorState.create({
      doc,
      selection: EditorSelection.single(at),
      extensions: [history(), markdown({ base: markdownLanguage })],
    });
    const view = { get state() { return state; }, dispatch(spec) { state = state.update(spec).state; }, focus() {} };
    return { view, get state() { return state; } };
  };
  const cases = [
    ['## Chapter overview', 'Heading 3', (view) => setHeading(view, 3), '### Chapter overview'],
    ['## Chapter overview', 'Heading 2', (view) => setHeading(view, 2), 'Chapter overview'],
    ['## Chapter overview', 'Paragraph', (view) => setHeading(view, 0), 'Chapter overview'],
    ['- item', 'Bullet list', (view) => toggleList(view, 'bullet'), 'item'],
    ['1. item', 'Numbered list', (view) => toggleList(view, 'ordered'), 'item'],
    ['- [x] item', 'Task list', (view) => toggleList(view, 'task'), 'item'],
    ['> quoted', 'Quote', (view) => toggleQuote(view), 'quoted'],
  ];
  for (const [doc, name, command, result] of cases) {
    it(`${name} on "${doc}": declined untouched, then made once the parse is ready`, () => {
      const e = blockEditor(doc, doc.length - 2);
      const before = e.state;
      // UX-WP02-B-F5: first the source's own parse fails (one request, nothing
      // planned); then the source parses, the command is planned, and the
      // candidate's parse fails (exactly two requests, both settings used up).
      for (const [finishes, requests] of [[0, 1], [1, 2]]) {
        parse.finishes = finishes;
        parse.misses = 1;
        parse.requests = 0;
        expect(command(e.view), `finishes ${finishes}`).toBe(false);
        expect(parse.requests, `finishes ${finishes}`).toBe(requests);
        expect(parse.finishes, `finishes ${finishes}`).toBe(0);
        expect(parse.misses, `finishes ${finishes}`).toBe(0);
        expect(e.state).toBe(before);
        expect(e.state.selection).toBe(before.selection);
        expect(undoDepth(e.state)).toBe(0);
      }
      parse.requests = 0;
      expect(command(e.view)).toBe(true);
      // The same two requests, both finished: the source's and the candidate's.
      expect(parse.requests).toBe(2);
      expect(e.state.doc.toString()).toBe(result);
      expect(undoDepth(e.state)).toBe(1);
    });
  }

  it('a candidate parse failure keeps several selections and the primary, with nothing recorded', () => {
    const doc = '## One\n## Two';
    let state = EditorState.create({
      doc,
      selection: EditorSelection.create([EditorSelection.range(4, 6), EditorSelection.range(12, 10)], 1),
      extensions: [history(), markdown({ base: markdownLanguage }), EditorState.allowMultipleSelections.of(true)],
    });
    const before = state;
    const dispatched = [];
    const view = { get state() { return state; }, dispatch(spec) { dispatched.push(spec); state = state.update(spec).state; }, focus() {} };
    parse.finishes = 1;
    parse.misses = 1;
    parse.requests = 0;
    expect(setHeading(view, 3)).toBe(false);
    expect(parse.requests).toBe(2);
    expect(parse.misses).toBe(0);
    expect(state).toBe(before);
    expect(dispatched).toHaveLength(0);
    expect(undoDepth(state)).toBe(0);
    expect(setHeading(view, 3)).toBe(true);
    expect(state.doc.toString()).toBe('### One\n### Two');
    expect(state.selection.mainIndex).toBe(1);
  });

  it('toolbar states read an unparsed selection as unread: inactive, no heading level', () => {
    const e = blockEditor('## Heading\n> - [x] task', 22);
    parse.unavailable = true;
    try {
      expect(blockFormatStates(e.state)).toEqual({
        quote: 'inactive', bullet: 'inactive', ordered: 'inactive', task: 'inactive', heading: null, headingMixed: false, headingLevels: [],
      });
    } finally {
      parse.unavailable = false;
    }
    expect(blockFormatStates(e.state)).toMatchObject({ quote: 'active', task: 'active', heading: 0 });
  });
});

// UX-WP02-C: Link and the Code block menu decide from the whole parse whether
// the selection is in an existing link or block. Without it, nothing changes:
// no link made inside a link, no block made inside a block.
describe('UX-WP02-C: an unavailable parse declines Link and code languages', () => {
  const editorAt = (doc, ranges) => {
    let state = EditorState.create({
      doc,
      selection: EditorSelection.create(ranges.map(([anchor, head]) => EditorSelection.range(anchor, head))),
      extensions: [history(), markdown({ base: markdownLanguage }), EditorState.allowMultipleSelections.of(true)],
    });
    const dispatched = [];
    const view = { get state() { return state; }, dispatch(spec) { dispatched.push(spec); state = state.update(spec).state; }, focus() {} };
    return { view, dispatched, get state() { return state; } };
  };
  const cases = [
    ['Link in an existing link', '[Docs](https://example.com)', [[2, 2]], insertLink,
      (e) => expect(e.state.sliceDoc(e.state.selection.main.from, e.state.selection.main.to)).toBe('https://example.com')],
    ['Link on plain text', 'see site', [[4, 8]], insertLink,
      (e) => expect(e.state.doc.toString()).toBe('see [site](https://)')],
    ['Code language in a block', '```py\nx\n```', [[7, 7]], (view) => setCodeBlockLanguage(view, 'js'),
      (e) => expect(e.state.doc.toString()).toBe('```js\nx\n```')],
    ['Code block on text', 'x', [[1, 1]], (view) => setCodeBlockLanguage(view, 'js'),
      (e) => expect(e.state.doc.toString()).toBe('x\n```js\n\n```')],
  ];
  for (const [name, doc, ranges, command, check] of cases) {
    it(`${name}: declined untouched, then done once the parse is ready`, () => {
      const e = editorAt(doc, ranges);
      const before = e.state;
      parse.misses = 1;
      expect(command(e.view)).toBe(false);
      expect(parse.misses).toBe(0);
      expect(e.state).toBe(before);
      expect(e.dispatched).toHaveLength(0);
      expect(undoDepth(e.state)).toBe(0);
      expect(command(e.view)).toBe(true);
      check(e);
    });
  }

  it('the Code block menu reads nothing until the published parse reaches the selection', () => {
    const e = editorAt('```py\nx\n```', [[7, 7]]);
    parse.unavailable = true;
    try {
      expect(codeLanguageStates(e.state)).toMatchObject({ read: false, blocks: 0, mixed: false, options: [] });
    } finally {
      parse.unavailable = false;
    }
    expect(codeLanguageStates(e.state)).toMatchObject({ read: true, blocks: 1, current: 'python' });
  });
});

// WP03B-1: Go to heading lists nothing it cannot read from a finished parse.
describe('WP03B-1: an unavailable parse lists no headings', () => {
  it('returns null rather than a partial or guessed list, then lists them once the parse finishes', () => {
    const doc = '# One\n\n## Two\n\n```\n# not\n```';
    const state = EditorState.create({ doc, extensions: [markdown({ base: markdownLanguage })] });
    parse.finishes = 0;
    parse.misses = 1;
    expect(documentHeadings(state)).toBeNull();
    parse.misses = 0;
    expect(documentHeadings(state).headings.map(({ text }) => text)).toEqual(['One', 'Two']);
  });
});

// WP03B-1-F1 A: an unavailable parse is neither a complete nor an incomplete
// inventory; once it finishes, raw HTML makes the inventory incomplete even
// where the parse found no heading past it.
describe('WP03B-1-F1: an unavailable parse, then an incomplete inventory', () => {
  it('returns null, then the safe headings with complete false', () => {
    const doc = '# Safe\n\n<div>\n# Real title\n</div>';
    const state = EditorState.create({ doc, extensions: [markdown({ base: markdownLanguage })] });
    parse.finishes = 0;
    parse.misses = 1;
    expect(documentHeadings(state)).toBeNull();
    parse.misses = 0;
    expect(documentHeadings(state)).toMatchObject({ headings: [{ text: 'Safe' }], omitted: 0, complete: false });
    const bare = EditorState.create({ doc: '<div>\n# Real title\n</div>', extensions: [markdown({ base: markdownLanguage })] });
    parse.misses = 1;
    expect(documentHeadings(bare)).toBeNull();
    parse.misses = 0;
    expect(documentHeadings(bare)).toEqual({ headings: [], omitted: 0, complete: false });
  });
});
