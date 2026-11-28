// Notes Editor WP01-F1: the CodeMirror source commands keep Markdown's meaning.
// Each runs against a real EditorState (Markdown with GFM, and history) behind
// a minimal view, so the edits, the selection and Undo are CodeMirror's own.
import { describe, expect, it, vi } from 'vitest';
import { EditorSelection, EditorState } from '@codemirror/state';
import { history, moveLineDown, redo, redoDepth, undo, undoDepth } from '@codemirror/commands';
import { ensureSyntaxTree, syntaxTreeAvailable } from '@codemirror/language';
import { markdown, markdownLanguage } from '@codemirror/lang-markdown';
import {
  addTableRow,
  codeIndentChange,
  codeNewlineChange,
  indentCode,
  navigateTableCell,
  tableNavigationTarget,
  deleteTableColumn,
  deleteTableRow,
  editTable,
  insertTable,
  insertTableColumn,
  insertTableRow,
  TABLE_EDITS,
  TABLE_LIMITS,
  tableAt,
  tableDimension,
  tableEditStates,
  bracketLabelLinkSpans,
  createRevealScroll,
  blockFormatStates,
  caretHelpContext,
  codeLanguageStates,
  documentHeadings,
  goToHeading,
  gotoLineCompositionHolds,
  gotoLineEnterOwner,
  gotoLineTarget,
  highlightedCodeLanguage,
  MARKDOWN_HELP,
  inlineFormatStates,
  insertHorizontalRule,
  insertLink,
  markdownHelpContextAt,
  setCodeBlockLanguage,
  setHeading,
  toggleInlineMark,
  toggleList,
  toggleQuote,
} from '../src/static/client/notes-editor-codemirror.js';
import { createMarkdownRenderer } from '../src/services/markdown-renderer.js';

// `⟨` and `⟩` mark the selection (anchor, head); one `⟨` alone is a caret.
function editor(marked) {
  const anchor = marked.indexOf('⟨');
  const doc0 = marked.replace('⟨', '');
  const close = doc0.indexOf('⟩');
  const doc = doc0.replace('⟩', '');
  let state = EditorState.create({
    doc,
    selection: EditorSelection.single(anchor, close < 0 ? anchor : close),
    extensions: [history(), markdown({ base: markdownLanguage }), EditorState.allowMultipleSelections.of(true)],
  });
  const view = {
    get state() { return state; },
    dispatch(spec) { state = state.update(spec).state; },
    focus() {},
  };
  return {
    view,
    text: () => state.doc.toString(),
    selected: () => state.sliceDoc(state.selection.main.from, state.selection.main.to),
    undo: () => undo(view),
    redo: () => redo(view),
    depth: () => undoDepth(state),
  };
}

describe('F1: inline formatting keeps Markdown meaning', () => {
  it('Task List keeps a checked task checked and leaves it unchanged', () => {
    const e = editor('⟨- [x] done\n- todo⟩');
    toggleList(e.view, 'task');
    expect(e.text()).toBe('- [x] done\n- [ ] todo');
    expect(e.depth()).toBe(1);
    e.undo();
    expect(e.text()).toBe('- [x] done\n- todo');
    // Plain lines and other list kinds become tasks; the existing task keeps
    // its own `*` marker and `X` (F2-B).
    const mixed = editor('⟨* [X] shipped\n1. next\nplain⟩');
    toggleList(mixed.view, 'task');
    expect(mixed.text()).toBe('* [X] shipped\n- [ ] next\n- [ ] plain');
    // All tasks already: the toggle removes the marks, as before.
    const all = editor('⟨- [x] a\n- [ ] b⟩');
    toggleList(all.view, 'task');
    expect(all.text()).toBe('a\nb');
  });

  it('Bold never treats escaped asterisks as its marks', () => {
    // `\*` before the word is a literal star, not part of a `**` run.
    const e = editor('a \\**⟨word⟩**');
    toggleInlineMark(e.view, '**');
    expect(e.text()).toBe('a \\****word****');
    expect(e.text()).toContain('\\*');
    expect(e.selected()).toBe('word');
    // A selection ending in an escaped star keeps it.
    const inside = editor('⟨**word\\**⟩');
    toggleInlineMark(inside.view, '**');
    expect(inside.text()).toContain('word\\*');
    // Real marks still come off, next to literal stars.
    const real = editor('\\***⟨word⟩**\\*');
    toggleInlineMark(real.view, '**');
    expect(real.text()).toBe('\\*word\\*');
    expect(real.selected()).toBe('word');
    real.undo();
    expect(real.text()).toBe('\\***word**\\*');
    // Italic: a literal star beside the word is not an italic mark.
    const italic = editor('\\*⟨word⟩\\*');
    toggleInlineMark(italic.view, '*');
    expect(italic.text()).toBe('\\**word*\\*');
  });

  it('a mark is not written where a backslash would escape it', () => {
    const e = editor('path\\⟨name⟩');
    toggleInlineMark(e.view, '**');
    expect(e.text()).toBe('path\\name');
    expect(e.depth()).toBe(0);
  });

  it('Inline Code uses a delimiter longer than any backtick run inside', () => {
    const e = editor('run ⟨a`b⟩ now');
    toggleInlineMark(e.view, '`');
    expect(e.text()).toBe('run ``a`b`` now');
    expect(e.selected()).toBe('a`b');
    expect(e.depth()).toBe(1);
    // Applied again, the span comes off whole.
    toggleInlineMark(e.view, '`');
    expect(e.text()).toBe('run a`b now');
    expect(e.selected()).toBe('a`b');
    e.undo();
    expect(e.text()).toBe('run ``a`b`` now');
    e.undo();
    expect(e.text()).toBe('run a`b now');
    e.redo();
    expect(e.text()).toBe('run ``a`b`` now');

    // Backticks at the edges are padded with one space, which Markdown strips.
    const edge = editor('⟨`x``⟩');
    toggleInlineMark(edge.view, '`');
    expect(edge.text()).toBe('``` `x`` ```');
    expect(edge.selected()).toBe('`x``');
    toggleInlineMark(edge.view, '`');
    expect(edge.text()).toBe('`x``');
    // The whole span selected comes off too; plain code is unchanged behavior.
    const whole = editor('see ⟨``a`b``⟩');
    toggleInlineMark(whole.view, '`');
    expect(whole.text()).toBe('see a`b');
    const plain = editor('a ⟨word here⟩');
    toggleInlineMark(plain.view, '`');
    expect(plain.text()).toBe('a `word here`');
    // Text between two spans is not a span to remove.
    const between = editor('`a`⟨ b ⟩`c`');
    toggleInlineMark(between.view, '`');
    expect(between.text()).toBe('`a` `b` `c`');
  });
});

describe('F2: fenced-code language in a blockquote', () => {
  it('changes the quoted fence’s language in place, keeping prefix, fence, metadata and body', () => {
    const source = 'Before\n\n> ```ts title="x"\n> const a = 1;\n> ```\n\nAfter';
    const e = editor(source.replace('const a', 'const ⟨a'));
    setCodeBlockLanguage(e.view, 'js');
    expect(e.text()).toBe(source.replace('```ts', '```js'));
    expect(e.depth()).toBe(1);
    e.undo();
    expect(e.text()).toBe(source);

    // A tilde fence with no language gains one; nothing else moves.
    const tilde = '> ~~~~\n> body\n> ~~~~';
    const t = editor(tilde.replace('body', 'bo⟨dy'));
    setCodeBlockLanguage(t.view, 'python');
    expect(t.text()).toBe('> ~~~~python\n> body\n> ~~~~');

    // Nested quotes and list items too.
    const nested = '> > ```js\n> > x\n> > ```';
    const n = editor(nested.replace('> > x', '> > ⟨x'));
    setCodeBlockLanguage(n.view, 'css');
    expect(n.text()).toBe(nested.replace('```js', '```css'));
    const listed = '- item\n\n  ```js\n  x\n  ```';
    const l = editor(listed.replace('  x', '  ⟨x'));
    setCodeBlockLanguage(l.view, 'yaml');
    expect(l.text()).toBe(listed.replace('```js', '```yaml'));
  });

  it('keeps top-level backtick and tilde fences working', () => {
    const e = editor('```ts title\nconst ⟨a = 1;\n```');
    setCodeBlockLanguage(e.view, 'bash');
    expect(e.text()).toBe('```bash title\nconst a = 1;\n```');
    const t = editor('~~~\nx⟨\n~~~');
    setCodeBlockLanguage(t.view, 'json');
    expect(t.text()).toBe('~~~json\nx\n~~~');
  });
});

describe('F4: a selection ending at a line start does not take that line', () => {
  it('Heading, lists and Quote format only the lines the selection covers', () => {
    const e = editor('⟨one\n⟩two');
    setHeading(e.view, 2);
    expect(e.text()).toBe('## one\ntwo');
    const multi = editor('⟨one\ntwo\n⟩\nthree');
    toggleList(multi.view, 'bullet');
    expect(multi.text()).toBe('- one\n- two\n\nthree');
    const quote = editor('⟨one\n⟩\ntwo');
    toggleQuote(quote.view);
    expect(quote.text()).toBe('> one\n\ntwo');
    // UX-WP02-B-F3: when the uncovered line would continue the new item or
    // quote lazily (`- two` then `three`), it is left out of it: declined.
    for (const [source, run] of [
      ['⟨one\ntwo\n⟩three', (view) => toggleList(view, 'bullet')],
      ['⟨one\n⟩two', (view) => toggleQuote(view)],
    ]) {
      const lazy = editor(source);
      const before = lazy.view.state;
      expect(run(lazy.view), source).toBe(false);
      expect(lazy.view.state, source).toBe(before);
    }
    // Single line, empty selection and a selection into the next line are unchanged.
    const single = editor('o⟨ne⟩\ntwo');
    setHeading(single.view, 1);
    expect(single.text()).toBe('# one\ntwo');
    const caret = editor('one\n⟨two');
    setHeading(caret.view, 3);
    expect(caret.text()).toBe('one\n### two');
    const into = editor('⟨one\nt⟩wo');
    setHeading(into.view, 1);
    expect(into.text()).toBe('# one\n# two');
    // A backward selection behaves the same.
    const backward = editor('⟨one\ntwo\nthree');
    const { view } = backward;
    view.dispatch({ selection: EditorSelection.single(8, 4) });
    expect(backward.selected()).toBe('two\n');
    setHeading(view, 1);
    expect(backward.text()).toBe('one\n# two\nthree');
  });
});

describe('F5: Add Row on ordinary GFM tables', () => {
  it('adds a row to a table without outer pipes, in its own style, as one Undo', () => {
    const source = 'Intro\n\nA | B\n--- | :-:\n1 | 2\n\nOutro';
    const e = editor(source.replace('1 | 2', '1 ⟨| 2'));
    expect(addTableRow(e.view)).toEqual({ ok: true });
    expect(e.text()).toBe(source.replace('1 | 2', '1 | 2\n | '));
    e.view.dispatch({ changes: { from: e.view.state.selection.main.head, insert: 'x' } });
    expect(e.text()).toBe(source.replace('1 | 2', '1 | 2\n x| '));
    // The new row is still part of the table: another row can follow it.
    expect(addTableRow(e.view)).toEqual({ ok: true });
    expect(e.text()).toBe(source.replace('1 | 2', '1 | 2\n x| \n | '));
    e.undo();
    e.undo();
    e.undo();
    expect(e.text()).toBe(source);
  });

  it('adds a row to framed and leading-pipe-only tables', () => {
    const framed = '| A | B |\n| --- | --- |\n| 1 | 2 |';
    const f = editor(framed.replace('| 1', '| ⟨1'));
    expect(addTableRow(f.view).ok).toBe(true);
    expect(f.text()).toBe(`${framed}\n|   |   |`);
    const leading = '| A | B\n| - | -\n| 1 | 2';
    const l = editor(leading.replace('| A', '⟨| A'));
    expect(addTableRow(l.view).ok).toBe(true);
    expect(l.text()).toBe('| A | B\n| - | -\n|   | \n| 1 | 2');
  });

  // WP03B-2: an escaped pipe is literal to the parse and the renderer alike,
  // so its table is no longer refused (WP03B-2's tests give it rows).
  it('still refuses complex or ambiguous tables untouched', () => {
    for (const table of [
      'A | B\n--- | ---\n`a|b` | 2',
      '| A | B |\n--- | ---\n| 1 | 2 |',
      'A | B\n--- | ---\n1 | 2 | 3',
    ]) {
      const e = editor(`⟨${table}`);
      const result = addTableRow(e.view);
      expect(result.ok, table).toBe(false);
      expect(e.text()).toBe(table);
      expect(e.depth()).toBe(0);
    }
  });
});

// WP01-F2: each command is checked against CreatorCrate's own renderer (the one
// stored Notes are shown with), so the Markdown's meaning, not just its text,
// is what is asserted.
const { renderMarkdown } = createMarkdownRenderer();
const html = (source) => renderMarkdown(source);
const count = (text, pattern) => (text.match(pattern) || []).length;

describe('F2-A: inline formatting keeps literal marks and neighbouring spans', () => {
  it('Bold and Italic never remove asterisks the parser reads as literal text', () => {
    const source = 'a** word **b';
    expect(html(source)).toBe('<p>a** word **b</p>\n');
    const e = editor('a** ⟨word⟩ **b');
    toggleInlineMark(e.view, '**');
    expect(e.text()).toBe('a** **word** **b');
    expect(html(e.text())).toBe('<p>a** <strong>word</strong> **b</p>\n');
    expect(e.selected()).toBe('word');
    expect(e.depth()).toBe(1);
    e.undo();
    expect(e.text()).toBe(source);
    e.redo();
    expect(e.text()).toBe('a** **word** **b');

    // With the spaces selected too, the stars beside them still stay.
    const spaced = editor('a**⟨ word ⟩**b');
    toggleInlineMark(spaced.view, '**');
    expect(spaced.text()).toBe('a** **word** **b');
    expect(count(spaced.text(), /\*/g)).toBe(8);

    const italic = editor('a* ⟨word⟩ *b');
    toggleInlineMark(italic.view, '*');
    expect(italic.text()).toBe('a* *word* *b');
    expect(html(italic.text())).toBe('<p>a* <em>word</em> *b</p>\n');
  });

  it('removes only marks the parser confirms around the selection', () => {
    const inside = editor('x **⟨word⟩** y');
    toggleInlineMark(inside.view, '**');
    expect(inside.text()).toBe('x word y');
    expect(inside.selected()).toBe('word');
    const whole = editor('x ⟨**word**⟩ y');
    toggleInlineMark(whole.view, '**');
    expect(whole.text()).toBe('x word y');
    expect(whole.selected()).toBe('word');
    // Through other emphasis on the same text.
    const both = editor('***⟨word⟩***');
    toggleInlineMark(both.view, '**');
    expect(both.text()).toBe('*word*');
    expect(html(both.text())).toBe('<p><em>word</em></p>\n');
    const bothItalic = editor('***⟨word⟩***');
    toggleInlineMark(bothItalic.view, '*');
    expect(bothItalic.text()).toBe('**word**');
    expect(html(bothItalic.text())).toBe('<p><strong>word</strong></p>\n');
    const strike = editor('a ~~⟨gone⟩~~ b');
    toggleInlineMark(strike.view, '~~');
    expect(strike.text()).toBe('a gone b');
    // Italic over bold text adds a mark; neither is lost.
    const stacked = editor('keep **⟨word⟩**');
    toggleInlineMark(stacked.view, '*');
    expect(stacked.text()).toBe('keep ***word***');
    expect(html(stacked.text())).toBe('<p>keep <em><strong>word</strong></em></p>\n');
  });

  it('refuses, unchanged, a mark that would re-pair the marks around it', () => {
    const source = '*a b* c';
    const e = editor('*a ⟨b* c⟩');
    toggleInlineMark(e.view, '**');
    expect(e.text()).toBe(source);
    expect(e.depth()).toBe(0);
    expect(html(e.text())).toBe('<p><em>a b</em> c</p>\n');
  });

  it('Inline Code never merges with neighbouring code spans', () => {
    const source = '`a`word`b`';
    const before = html(source);
    expect(before).toBe('<p><code>a</code>word<code>b</code></p>\n');
    const e = editor('`a`⟨word⟩`b`');
    toggleInlineMark(e.view, '`');
    expect(e.text()).toBe(source);
    expect(html(e.text())).toBe(before);
    expect(e.depth()).toBe(0);
    // An unpaired backtick just before: no new run that could merge with it.
    const lone = editor('x`⟨y⟩');
    toggleInlineMark(lone.view, '`');
    expect(lone.text()).toBe('x`y');
    expect(lone.depth()).toBe(0);
    // With space between, the span is made and all three read as code.
    const spaced = editor('`a` ⟨word⟩ `b`');
    toggleInlineMark(spaced.view, '`');
    expect(spaced.text()).toBe('`a` `word` `b`');
    expect(html(spaced.text())).toBe('<p><code>a</code> <code>word</code> <code>b</code></p>\n');
    expect(spaced.selected()).toBe('word');
    spaced.undo();
    expect(spaced.text()).toBe('`a` word `b`');
    // Embedded backticks still get a longer delimiter, and render as one span.
    const embedded = editor('run ⟨a`b⟩ now');
    toggleInlineMark(embedded.view, '`');
    expect(html(embedded.text())).toBe('<p>run <code>a`b</code> now</p>\n');
  });
});

describe('F2-B: Task List leaves existing tasks exactly as written', () => {
  it('keeps a `*` task with `[X]` unchanged and converts only the other line, as one Undo', () => {
    const source = '* [X] done\n- todo';
    const e = editor(`⟨${source}⟩`);
    toggleList(e.view, 'task');
    expect(e.text()).toBe('* [X] done\n- [ ] todo');
    expect(e.depth()).toBe(1);
    e.undo();
    expect(e.text()).toBe(source);
    e.redo();
    expect(e.text()).toBe('* [X] done\n- [ ] todo');
    // Unchecked `+` tasks and a bullet's own marker and spacing stay too.
    const kept = editor('⟨+ [ ] open\n  *  [x] nested\n+ next\nplain⟩');
    toggleList(kept.view, 'task');
    expect(kept.text()).toBe('+ [ ] open\n  *  [x] nested\n+ [ ] next\n- [ ] plain');
    // A selection of tasks only still toggles them off.
    const all = editor('⟨* [X] a\n- [ ] b⟩');
    toggleList(all.view, 'task');
    expect(all.text()).toBe('a\nb');
  });
});

describe('F2-C: fenced-code language keeps the fence’s metadata', () => {
  it('Plain text then JavaScript on a quoted fence with title="x"', () => {
    const source = 'Before\n\n> ```ts title="x"\n> const a = 1;\n> ```\n\n```py\nz\n```\nAfter';
    const e = editor(source.replace('const a', 'const ⟨a'));
    setCodeBlockLanguage(e.view, '');
    const plain = source.replace('```ts title="x"', '```text title="x"');
    expect(e.text()).toBe(plain);
    expect(html(e.text())).toContain('<blockquote>\n<pre><code class="language-text">const a = 1;\n</code></pre>\n</blockquote>');
    setCodeBlockLanguage(e.view, 'js');
    const js = source.replace('```ts title="x"', '```js title="x"');
    expect(e.text()).toBe(js);
    expect(html(e.text())).toContain('<blockquote>\n<pre><code class="language-js">const a = 1;\n</code></pre>\n</blockquote>');
    // The neighbouring fence is untouched; one block each, no duplicate.
    expect(html(e.text())).toContain('<pre><code class="language-py">z\n</code></pre>');
    expect(count(html(e.text()), /<pre>/g)).toBe(2);
    expect(e.depth()).toBe(2);
    e.undo();
    expect(e.text()).toBe(plain);
    e.undo();
    expect(e.text()).toBe(source);
    e.redo();
    e.redo();
    expect(e.text()).toBe(js);
    // Plain text, then Plain text again: the second is no change and no Undo step.
    setCodeBlockLanguage(e.view, '');
    setCodeBlockLanguage(e.view, '');
    expect(e.text()).toBe(plain);
    expect(e.depth()).toBe(3);
  });

  it('a fence without metadata still loses its language; a metadata-only fence gains one in front', () => {
    const e = editor('~~~~ts\nx⟨\n~~~~');
    setCodeBlockLanguage(e.view, '');
    expect(e.text()).toBe('~~~~\nx\n~~~~');
    expect(html(e.text())).toBe('<pre><code>x\n</code></pre>\n');
    const meta = editor('- item\n\n  ``` title="x"\n  ⟨y\n  ```');
    setCodeBlockLanguage(meta.view, 'css');
    expect(meta.text()).toBe('- item\n\n  ``` css title="x"\n  y\n  ```');
    expect(html(meta.text())).toContain('<code class="language-css">y\n</code>');
  });
});

describe('F2-D: Add Row on indented and short-row GFM tables', () => {
  const bodyRows = (rendered) => count(rendered.split('<tbody>')[1] || '', /<tr>/g);

  it('keeps a three-space-indented pipeless table a table', () => {
    const source = 'Intro\n\n   A | B\n   --- | ---\n   1 | 2\n\nOutro';
    expect(bodyRows(html(source))).toBe(1);
    const e = editor(source.replace('   1 | 2', '   1 ⟨| 2'));
    expect(addTableRow(e.view)).toEqual({ ok: true });
    expect(e.text()).toBe(source.replace('   1 | 2', '   1 | 2\n   | '));
    let rendered = html(e.text());
    expect(rendered).not.toContain('<pre>');
    expect(bodyRows(rendered)).toBe(2);
    // Typing goes into the new row's first cell.
    e.view.dispatch({ changes: { from: e.view.state.selection.main.head, insert: 'x' } });
    expect(e.text()).toBe(source.replace('   1 | 2', '   1 | 2\n   x| '));
    rendered = html(e.text());
    expect(rendered).toContain('<tr>\n<td>x</td>\n<td></td>\n</tr>');
    expect(rendered).not.toContain('<pre>');
    e.undo();
    e.undo();
    expect(e.text()).toBe(source);
  });

  it('accepts a parser-confirmed short body row without pipes', () => {
    const source = '| A | B |\n| --- | --- |\n1\n\nAfter';
    expect(html(source)).toContain('<tr>\n<td>1</td>\n<td></td>\n</tr>');
    const e = editor(source.replace('\n1\n', '\n⟨1\n'));
    expect(addTableRow(e.view)).toEqual({ ok: true });
    expect(e.text()).toBe(source.replace('\n1\n', '\n1\n|   |   |\n'));
    const rendered = html(e.text());
    expect(bodyRows(rendered)).toBe(2);
    expect(rendered).toContain('<td>1</td>');
    expect(e.depth()).toBe(1);
    e.undo();
    expect(e.text()).toBe(source);
    // From the header, the row goes first in the body, before the short row.
    const head = editor(`⟨${source}`);
    expect(addTableRow(head.view).ok).toBe(true);
    expect(head.text()).toBe(source.replace('| --- | --- |\n', '| --- | --- |\n|   |   |\n'));
    expect(bodyRows(html(head.text()))).toBe(2);
  });

  // WP03B-2: escaped pipes and code spans read alike in the parse and the
  // renderer, so those tables now gain rows (WP03B-2's tests); these do not.
  it('still refuses quoted and over-long tables untouched', () => {
    for (const table of [
      '> A | B\n> --- | ---\n> 1 | 2',
      '   A | B\n   --- | ---\n   1 | 2 | 3',
    ]) {
      const e = editor(table.replace(/\n([^\n]*)$/, '\n⟨$1'));
      const result = addTableRow(e.view);
      expect(result.ok, table).toBe(false);
      expect(e.text()).toBe(table);
      expect(e.depth()).toBe(0);
    }
  });
});

// WP01-F3: several selections are formatted as one transaction, checked as a
// whole against the parse; refused commands dispatch nothing; Plain text is
// idempotent; the check parses the document once, however many selections.
function multi(doc, ranges, extensions = [markdown({ base: markdownLanguage })]) {
  let state = EditorState.create({
    doc,
    selection: EditorSelection.create(ranges.map(([from, to]) => EditorSelection.range(from, to))),
    extensions: [history(), ...extensions, EditorState.allowMultipleSelections.of(true)],
  });
  const dispatched = [];
  const view = {
    get state() { return state; },
    dispatch(spec) { dispatched.push(spec); state = state.update(spec).state; },
    focus() {},
  };
  return {
    view,
    dispatched,
    text: () => state.doc.toString(),
    selections: () => state.selection.ranges.map((range) => state.sliceDoc(range.from, range.to)),
    type: (text) => view.dispatch({
      changes: { from: state.selection.main.head, insert: text },
      selection: { anchor: state.selection.main.head + text.length },
      userEvent: 'input.type',
    }),
    undo: () => undo(view),
    depth: () => undoDepth(state),
  };
}

describe('WP01-F3 F1: touching and combined selections', () => {
  it('Bold on two touching selections (Ctrl+D in `aaaa`) makes one strong span, as one Undo', () => {
    expect(html('aaaa')).toBe('<p>aaaa</p>\n');
    const e = multi('aaaa', [[0, 2], [2, 4]]);
    toggleInlineMark(e.view, '**');
    expect(e.text()).toBe('**aaaa**');
    expect(html(e.text())).toBe('<p><strong>aaaa</strong></p>\n');
    expect(e.text()).not.toContain('****');
    expect(e.selections()).toEqual(['aa', 'aa']);
    expect(e.dispatched).toHaveLength(1);
    expect(e.depth()).toBe(1);
    // Applied again on the same two selections, the span comes off.
    toggleInlineMark(e.view, '**');
    expect(e.text()).toBe('aaaa');
    expect(e.selections()).toEqual(['aa', 'aa']);
    e.undo();
    expect(e.text()).toBe('**aaaa**');
    e.undo();
    expect(e.text()).toBe('aaaa');
    // Italic and Strikethrough alike.
    const italic = multi('aaaa', [[0, 2], [2, 4]]);
    toggleInlineMark(italic.view, '*');
    expect(html(italic.text())).toBe('<p><em>aaaa</em></p>\n');
    const strike = multi('aaaa', [[0, 2], [2, 4]]);
    toggleInlineMark(strike.view, '~~');
    expect(strike.text()).toBe('~~aaaa~~');
    expect(html(strike.text())).toMatch(/^<p><(s|del)>aaaa<\/\1><\/p>\n$/);
  });

  it('Inline Code on two touching selections makes one code span without literal backticks', () => {
    const e = multi('aaaa', [[0, 2], [2, 4]]);
    toggleInlineMark(e.view, '`');
    expect(e.text()).toBe('`aaaa`');
    expect(html(e.text())).toBe('<p><code>aaaa</code></p>\n');
    expect(e.selections()).toEqual(['aa', 'aa']);
    expect(e.depth()).toBe(1);
    toggleInlineMark(e.view, '`');
    expect(e.text()).toBe('aaaa');
    e.undo();
    e.undo();
    expect(e.text()).toBe('aaaa');
  });

  it('separate selections are each formatted, in one transaction and one Undo', () => {
    const e = multi('aa bb cc', [[0, 2], [6, 8]]);
    toggleInlineMark(e.view, '**');
    expect(e.text()).toBe('**aa** bb **cc**');
    expect(html(e.text())).toBe('<p><strong>aa</strong> bb <strong>cc</strong></p>\n');
    expect(e.selections()).toEqual(['aa', 'cc']);
    expect(e.dispatched).toHaveLength(1);
    e.undo();
    expect(e.text()).toBe('aa bb cc');
    const code = multi('aa `b` cc', [[0, 2], [7, 9]]);
    toggleInlineMark(code.view, '`');
    expect(html(code.text())).toBe('<p><code>aa</code> <code>b</code> <code>cc</code></p>\n');
  });

  it('refuses the whole command, untouched, when the combined edits would change meaning', () => {
    // Each selection alone is safe; together the new marks re-pair across `_`.
    const source = 'aa__';
    for (const single of [[[0, 2]], [[3, 4]]]) {
      const alone = multi(source, single);
      toggleInlineMark(alone.view, '**');
      expect(alone.text()).not.toBe(source);
    }
    expect(html('**aa**_**_**')).toContain('<em>**</em>');
    const e = multi(source, [[0, 2], [3, 4]]);
    toggleInlineMark(e.view, '**');
    expect(e.text()).toBe(source);
    expect(e.dispatched).toHaveLength(0);
    expect(e.depth()).toBe(0);
    expect(e.selections()).toEqual(['aa', '_']);
  });

  it('applies nothing when any one selection is unsafe (no partial formatting)', () => {
    const source = String.raw`path\name word`;
    const e = multi(source, [[5, 9], [10, 14]]);
    toggleInlineMark(e.view, '**');
    expect(e.text()).toBe(source);
    expect(e.dispatched).toHaveLength(0);
    expect(e.selections()).toEqual(['name', 'word']);
    const code = multi('`a`word`b` and more', [[3, 7], [15, 19]]);
    toggleInlineMark(code.view, '`');
    expect(code.text()).toBe('`a`word`b` and more');
    expect(code.dispatched).toHaveLength(0);
  });
});

describe('WP01-F3 F2: a refused inline command leaves typing history alone', () => {
  it('x, type `, Inline Code (refused), type z: one Undo takes back the typing', () => {
    const e = multi('x', [[1, 1]]);
    e.type('`');
    toggleInlineMark(e.view, '`');
    expect(e.text()).toBe('x`');
    expect(e.dispatched).toHaveLength(1);
    e.type('z');
    expect(e.text()).toBe('x`z');
    expect(e.depth()).toBe(1);
    e.undo();
    expect(e.text()).toBe('x');
    // A refused Bold between typing is no step either; a made one still is.
    const bold = multi(String.raw`a\b`, [[3, 3]]);
    bold.type('c');
    bold.view.dispatch({ selection: EditorSelection.single(2, 4) });
    toggleInlineMark(bold.view, '**');
    expect(bold.text()).toBe(String.raw`a\bc`);
    expect(bold.depth()).toBe(1);
    const made = multi('ab', [[2, 2]]);
    made.type('c');
    made.view.dispatch({ selection: EditorSelection.single(0, 3) });
    toggleInlineMark(made.view, '**');
    made.view.dispatch({ selection: EditorSelection.cursor(7) });
    made.type('d');
    expect(made.text()).toBe('**abc**d');
    expect(made.depth()).toBe(3);
  });
});

describe('WP01-F3 F3: Plain text on a `text` fence changes nothing', () => {
  it('re-selecting Plain text leaves a `text` fence, with or without metadata, unchanged', () => {
    for (const source of ['```text\nexample\n```', '> ```text title="x"\n> example\n> ```', '~~~text\nexample\n~~~', '```\nexample\n```']) {
      const e = editor(source.replace('example', 'ex⟨ample'));
      setCodeBlockLanguage(e.view, '');
      expect(e.text(), source).toBe(source);
      expect(e.depth(), source).toBe(0);
    }
    expect(html('```text\nexample\n```')).toBe('<pre><code class="language-text">example\n</code></pre>\n');
  });

  it('ts title="x" → Plain text → Plain text → js keeps the metadata, two Undo steps', () => {
    const source = '```ts title="x"\nconst a = 1;\n```';
    const e = editor(source.replace('const a', 'const ⟨a'));
    setCodeBlockLanguage(e.view, '');
    expect(e.text()).toBe('```text title="x"\nconst a = 1;\n```');
    setCodeBlockLanguage(e.view, '');
    expect(e.text()).toBe('```text title="x"\nconst a = 1;\n```');
    setCodeBlockLanguage(e.view, 'js');
    expect(e.text()).toBe('```js title="x"\nconst a = 1;\n```');
    expect(html(e.text())).toContain('<code class="language-js">');
    expect(e.depth()).toBe(2);
    e.undo();
    e.undo();
    expect(e.text()).toBe(source);
  });
});

describe('WP01-F3 F4: formatting checks parse the document once, not once per selection', () => {
  // Counts block parses: lezer-markdown asks each block parser at every block
  // start, so this counts how often the one long paragraph is (re)parsed.
  let parses = 0;
  const counter = { parseBlock: [{ name: 'ParseCounter', parse() { parses += 1; return false; } }] };
  const paragraph = Array.from({ length: 12000 }, (_, index) => `w${index % 10}xyz`).join(' ');

  it('one or ten selections in a 72,000-character paragraph cost one candidate parse', () => {
    expect(paragraph.length).toBeGreaterThanOrEqual(71999);
    const ranges = Array.from({ length: 10 }, (_, index) => [index * 7200, index * 7200 + 5]);
    for (const [selections, mark] of [[1, '**'], [10, '**'], [10, '`']]) {
      const e = multi(paragraph, ranges.slice(0, selections), [markdown({ base: markdownLanguage, extensions: [counter] })]);
      ensureSyntaxTree(e.view.state, paragraph.length, 5000);
      parses = 0;
      toggleInlineMark(e.view, mark);
      // One parse of the checked candidate, one of the dispatched transaction.
      expect(parses, `${selections} × ${mark}`).toBeLessThanOrEqual(2);
      expect(e.dispatched).toHaveLength(1);
      expect(e.depth()).toBe(1);
      expect(e.text().length).toBe(paragraph.length + selections * mark.length * 2);
      const tag = mark === '`' ? 'code' : 'strong';
      const rendered = html(e.text());
      expect(rendered.startsWith(`<p><${tag}>w0xyz</${tag}> w1xyz`)).toBe(true);
      expect(count(rendered, new RegExp(`<${tag}>`, 'g'))).toBe(selections);
    }
  });
});

// UX-WP01-F5B: the help strip names the Markdown at a source position, read
// from CodeMirror's own Markdown parse (never a second parser or a regex).
describe('UX-WP01-F5B: Markdown help context from the parse', () => {
  const parsed = (doc, selection) => {
    const state = EditorState.create({
      doc,
      selection,
      extensions: [markdown({ base: markdownLanguage }), EditorState.allowMultipleSelections.of(true)],
    });
    ensureSyntaxTree(state, doc.length, 5000);
    return state;
  };
  // The context of the character `offset` into the first `needle`.
  const at = (doc, needle, offset = 0) => {
    const index = doc.indexOf(needle);
    expect(index, needle).toBeGreaterThanOrEqual(0);
    return markdownHelpContextAt(parsed(doc), index + offset);
  };
  const topic = (doc, needle, offset) => at(doc, needle, offset)?.topic ?? null;

  it('Bold, Italic and Strikethrough: their delimiters and the text they enclose', () => {
    const doc = 'Say **Important text** and *Italic text* and ~~Completed~~ here.';
    for (const [needle, expected] of [['**Imp', 'bold'], ['Important', 'bold'], ['text**', 'bold'], ['** and', 'bold'],
      ['*Italic', 'italic'], ['Italic text', 'italic'], ['t* and', 'italic'],
      ['~~Comp', 'strikethrough'], ['Completed', 'strikethrough'], ['d~~', 'strikethrough']]) {
      expect(topic(doc, needle), needle).toBe(expected);
    }
    // Ordinary text around them has no topic.
    expect(topic(doc, 'Say')).toBeNull();
    expect(topic(doc, ' and *', 1)).toBeNull();
    expect(topic(doc, 'here')).toBeNull();
  });

  it('escaped marks are literal text, never formatting', () => {
    const doc = 'Plain \\*\\*not bold\\*\\* and \\~~not struck\\~~ and \\`not code\\`.';
    for (const needle of ['\\*\\*', 'not bold', 'not struck', 'not code', '\\`']) expect(topic(doc, needle), needle).toBeNull();
  });

  it('headings 1–4 (and Setext) with their level, on the mark and the text', () => {
    const doc = '# One\n\n## Two\n\n### Three\n\n#### Four\n\nSetext\n======\n';
    expect(at(doc, '# One')).toEqual({ topic: 'heading', detail: 'Level 1' });
    expect(at(doc, 'Two')).toEqual({ topic: 'heading', detail: 'Level 2' });
    expect(at(doc, '###')).toEqual({ topic: 'heading', detail: 'Level 3' });
    expect(at(doc, 'Four')).toEqual({ topic: 'heading', detail: 'Level 4' });
    expect(at(doc, 'Setext')).toEqual({ topic: 'heading', detail: 'Level 1' });
  });

  it('quotes, bullet, numbered and task lists; a task’s marker is the task’s', () => {
    const doc = '> Quoted text\n\n- Item\n\n1. Item one\n\n- [ ] Open task\n- [x] Completed task\n';
    expect(topic(doc, '>')).toBe('quote');
    expect(topic(doc, 'Quoted')).toBe('quote');
    expect(topic(doc, '- Item')).toBe('bullet');
    expect(topic(doc, 'Item\n')).toBe('bullet');
    expect(topic(doc, '1.')).toBe('ordered');
    expect(topic(doc, 'Item one')).toBe('ordered');
    for (const needle of ['- [ ]', '[ ]', 'Open task', '- [x]', '[x]', 'Completed task']) expect(topic(doc, needle), needle).toBe('task');
  });

  it('links, inline code, fenced code with its language, and tables', () => {
    const doc = 'See [Display text](https://example.com) and `count`.\n\n'
      + '```js\nconst total = 1;\n```\n\n'
      + '~~~\nplain *not italic*\n~~~\n\n'
      + '```mermaid title="x"\ngraph\n```\n\n'
      + '```zz-unknown\nx\n```\n\n'
      + '| Name | Role |\n| ---- | ---- |\n| Ada  | Lead |\n';
    for (const needle of ['[Display', 'Display text', '](', 'example.com', 'com)']) expect(topic(doc, needle), needle).toBe('link');
    for (const needle of ['`count', 'count`', 't`.']) expect(topic(doc, needle), needle).toBe('code');
    for (const needle of ['```js', 'js\n', 'const total', '```\n\n~~~']) expect(at(doc, needle), needle).toEqual({ topic: 'codeBlock', detail: 'Language: JavaScript' });
    // Source characters in a block are code, not formatting.
    expect(at(doc, 'not italic')).toEqual({ topic: 'codeBlock', detail: 'No language' });
    expect(at(doc, 'graph')).toEqual({ topic: 'codeBlock', detail: 'Language: mermaid (not highlighted)' });
    expect(at(doc, 'zz-unknown')).toEqual({ topic: 'codeBlock', detail: 'Language: zz-unknown (not highlighted)' });
    for (const needle of ['| Name', 'Role', '| ----', '----', 'Ada', 'Lead |']) expect(topic(doc, needle), needle).toBe('table');
  });

  it('nested syntax shows its most specific construct', () => {
    const doc = '- Use `npm test` now\n\n> Some **bold** words\n\n- [ ] Ship **it**\n\n## Title with `code`\n\n[**Bold link**](u)\n';
    expect(topic(doc, 'npm')).toBe('code');
    expect(topic(doc, 'Use')).toBe('bullet');
    expect(topic(doc, 'bold**')).toBe('bold');
    expect(topic(doc, 'Some')).toBe('quote');
    expect(topic(doc, 'it**')).toBe('bold');
    expect(topic(doc, 'Ship')).toBe('task');
    expect(topic(doc, 'code`')).toBe('code');
    expect(at(doc, 'Title')).toEqual({ topic: 'heading', detail: 'Level 2' });
    expect(topic(doc, 'Bold link')).toBe('bold');
    expect(topic(doc, '](u)')).toBe('link');
  });

  it('indented code, HTML blocks and images are not read as formatting', () => {
    const doc = 'Para\n\n    **indented code**\n\n<div>\n**html**\n</div>\n\n![**alt**](i.png)\n';
    expect(topic(doc, 'indented')).toBeNull();
    expect(topic(doc, 'html')).toBeNull();
    expect(topic(doc, 'alt')).toBeNull();
  });

  it('the caret reads the character before it, or after it at a line’s start; the primary selection decides', () => {
    const doc = '# Heading\nplain **bold** plain';
    const caret = (pos) => caretHelpContext(parsed(doc, EditorSelection.cursor(pos)))?.topic ?? null;
    expect(caret(0)).toBe('heading');
    expect(caret(9)).toBe('heading');
    expect(caret(doc.indexOf('plain'))).toBeNull();
    expect(caret(doc.indexOf('bold') + 2)).toBe('bold');
    expect(caret(doc.indexOf('** plain') + 2)).toBe('bold');
    expect(caret(doc.length)).toBeNull();
    // Several selections: the primary one's head, wherever the others are.
    const many = (main) => caretHelpContext(parsed(doc, EditorSelection.create(
      [EditorSelection.cursor(3), EditorSelection.cursor(doc.indexOf('bold') + 1), EditorSelection.cursor(doc.length)], main)))?.topic ?? null;
    expect(many(0)).toBe('heading');
    expect(many(1)).toBe('bold');
    expect(many(2)).toBeNull();
  });

  it('an edit that changes the syntax changes the context; reading it never changes the state', () => {
    let state = parsed('make this bold', EditorSelection.cursor(7));
    expect(caretHelpContext(state)).toBeNull();
    state = state.update({ changes: [{ from: 5, insert: '**' }, { from: 9, insert: '**' }] }).state;
    ensureSyntaxTree(state, state.doc.length, 5000);
    expect(caretHelpContext(state)?.topic).toBe('bold');
    const before = state;
    markdownHelpContextAt(state, 6);
    caretHelpContext(state);
    expect(state).toBe(before);
    expect(state.doc.toString()).toBe('make **this** bold');
  });

  it('a position the parse has not reached has no context yet; out of range is none', () => {
    const long = Array.from({ length: 4000 }, (_, index) => `Line ${index} with **bold** text`).join('\n\n');
    const state = EditorState.create({ doc: long, extensions: [markdown({ base: markdownLanguage })] });
    const last = long.lastIndexOf('bold');
    // Whatever the initial parse reached, an unparsed position reads as none.
    const expected = syntaxTreeAvailable(state, last + 1) ? 'bold' : null;
    expect(markdownHelpContextAt(state, last)?.topic ?? null).toBe(expected);
    expect(markdownHelpContextAt(state, -1)).toBeNull();
    expect(markdownHelpContextAt(state, long.length + 1)).toBeNull();
  });
});

describe('UX-WP01-F5B-F1: a code block’s language reads as the highlighter matches it', () => {
  const name = (info) => highlightedCodeLanguage(info)?.name ?? null;
  const detail = (info) => {
    const doc = `\`\`\`${info}
return 1
\`\`\`
`;
    const state = EditorState.create({ doc, extensions: [markdown({ base: markdownLanguage })] });
    ensureSyntaxTree(state, doc.length, 5000);
    return markdownHelpContextAt(state, doc.indexOf('return'));
  };

  it('canonical identifiers, aliases and CodeMirror’s fuzzy matches (python3) resolve as the parser does', () => {
    for (const [info, expected] of [
      ['js', 'JavaScript'], ['javascript', 'JavaScript'], ['jsx', 'JavaScript'], ['ts', 'TypeScript'], ['tsx', 'TypeScript'],
      ['json', 'JSON'], ['html', 'HTML'], ['xml', 'HTML'], ['css', 'CSS'], ['python', 'Python'], ['py', 'Python'],
      ['python3', 'Python'], ['PY', 'Python'], ['bash', 'Shell'], ['zsh', 'Shell'], ['yaml', 'YAML'], ['yml', 'YAML'],
      // The parser hands over the info string's first word only.
      ['python3 title="x"', 'Python'], ['python title="x"', 'Python'],
    ]) {
      expect(name(info), info).toBe(expected);
      expect(detail(info), info).toEqual({ topic: 'codeBlock', detail: `Language: ${expected}` });
    }
  });

  it('unknown languages keep their literal name, metadata and no language read as none', () => {
    for (const info of ['mermaid', 'zz-unknown', 'rust']) {
      expect(name(info), info).toBeNull();
      expect(detail(info), info).toEqual({ topic: 'codeBlock', detail: `Language: ${info} (not highlighted)` });
    }
    // Long names are cut short; markup stays literal text in the detail.
    expect(detail('<b>very-long-unknown-language-name</b>').detail).toBe('Language: <b>very-long-unknown-la… (not highlighted)');
    expect(name('')).toBeNull();
    expect(detail('')).toEqual({ topic: 'codeBlock', detail: 'No language' });
    expect(detail('title="x"')).toEqual({ topic: 'codeBlock', detail: 'No language' });
  });

  it('a metadata-only info string is no language, even when its value names one', () => {
    for (const info of ['title="python"', 'title="javascript"', "title='python'", '{.python}', 'title="x"', 'title="x" python']) {
      expect(detail(info), info).toEqual({ topic: 'codeBlock', detail: 'No language' });
    }
  });
});

// UX-WP02-A: existing inline formatting is recognised from Markdown's parse at
// the caret or within a selection, and its active command removes the whole
// span; the toolbar reads the same parse as active, inactive or mixed.
const caretAt = (e) => e.view.state.selection.main.head;
const NONE = { bold: 'inactive', italic: 'inactive', strikethrough: 'inactive', code: 'inactive' };

describe('UX-WP02-A A: an existing span comes off whole from a caret or partial selection', () => {
  it('Bold: caret, partial word, content and whole span each remove the span, as one Undo', () => {
    const e = editor('x **impor⟨tant text** y');
    toggleInlineMark(e.view, '**');
    expect(e.text()).toBe('x important text y');
    expect(html(e.text())).toBe('<p>x important text y</p>\n');
    expect(caretAt(e)).toBe('x impor'.length);
    expect(e.view.state.selection.main.empty).toBe(true);
    expect(e.depth()).toBe(1);
    e.undo();
    expect(e.text()).toBe('x **important text** y');
    expect(caretAt(e)).toBe('x **impor'.length);
    e.redo();
    expect(e.text()).toBe('x important text y');
    expect(caretAt(e)).toBe('x impor'.length);

    const partial = editor('**⟨impor⟩tant text**');
    toggleInlineMark(partial.view, '**');
    expect(partial.text()).toBe('important text');
    expect(partial.selected()).toBe('impor');
    const word = editor('**important te⟨x⟩t**');
    toggleInlineMark(word.view, '**');
    expect(word.text()).toBe('important text');
    expect(word.selected()).toBe('x');

    const content = editor('**⟨important text⟩**');
    toggleInlineMark(content.view, '**');
    expect(content.text()).toBe('important text');
    expect(content.selected()).toBe('important text');
    const whole = editor('⟨**important text**⟩');
    toggleInlineMark(whole.view, '**');
    expect(whole.text()).toBe('important text');
    expect(whole.selected()).toBe('important text');
    // A selection reaching into the marks keeps only the text.
    const marks = editor('**⟨important text**⟩');
    toggleInlineMark(marks.view, '**');
    expect(marks.text()).toBe('important text');
    expect(marks.selected()).toBe('important text');
  });

  it('Italic, Strikethrough and Inline code do the same', () => {
    for (const [marked, mark, expected, selected] of [
      ['an *ital⟨ic phrase* here', '*', 'an italic phrase here', ''],
      ['an *⟨ital⟩ic phrase* here', '*', 'an italic phrase here', 'ital'],
      ['an ⟨*italic phrase*⟩ here', '*', 'an italic phrase here', 'italic phrase'],
      ['a ~~gone ⟨text~~ b', '~~', 'a gone text b', ''],
      ['a ~~go⟨ne te⟩xt~~ b', '~~', 'a gone text b', 'ne te'],
      ['a ~~⟨gone text⟩~~ b', '~~', 'a gone text b', 'gone text'],
      ['run `co⟨unt` now', '`', 'run count now', ''],
      ['run `⟨co⟩unt` now', '`', 'run count now', 'co'],
      ['run ⟨`count`⟩ now', '`', 'run count now', 'count'],
    ]) {
      const e = editor(marked);
      toggleInlineMark(e.view, mark);
      expect(e.text(), marked).toBe(expected);
      expect(e.selected(), marked).toBe(selected);
      expect(e.depth(), marked).toBe(1);
      e.undo();
      expect(e.text(), marked).toBe(marked.replace(/[⟨⟩]/g, ''));
    }
  });

  it('ordinary text and a caret outside any span keep the existing commands', () => {
    const plain = editor('some ⟨word⟩ here');
    toggleInlineMark(plain.view, '**');
    expect(plain.text()).toBe('some **word** here');
    expect(plain.selected()).toBe('word');
    const caret = editor('plain ⟨text');
    toggleInlineMark(caret.view, '*');
    expect(caret.text()).toBe('plain *italic text*text');
    expect(caret.selected()).toBe('italic text');
    // Just after a span's closing mark is outside it: it is not removed.
    const after = editor('**ab**⟨ next');
    toggleInlineMark(after.view, '**');
    expect(after.text()).toContain('**ab**');
    // Another formatting's span is not this command's to remove.
    const other = editor('*ita⟨lic*');
    toggleInlineMark(other.view, '~~');
    expect(other.text()).toContain('*ita');
    expect(other.text()).toContain('~~');
  });
});

describe('UX-WP02-A B: recognition follows the parse', () => {
  it('alternate delimiters come off as written', () => {
    for (const [marked, mark, expected] of [
      ['__bo⟨ld__ x', '**', 'bold x'],
      ['_ita⟨lic_ x', '*', 'italic x'],
      ['__⟨bo⟩ld__', '**', 'bold'],
    ]) {
      const e = editor(marked);
      toggleInlineMark(e.view, mark);
      expect(e.text(), marked).toBe(expected);
    }
  });

  it('escaped markers and code are never taken for formatting', () => {
    const escaped = editor(String.raw`\*\*not ⟨bold\*\*`);
    expect(inlineFormatStates(escaped.view.state).bold).toBe('inactive');
    const literal = editor('`**no⟨t**`');
    expect(inlineFormatStates(literal.view.state)).toMatchObject({ bold: 'inactive', code: 'active' });
    // Bold inside a code span: the code span's characters stay as they are.
    toggleInlineMark(literal.view, '**');
    expect(literal.text()).toContain('`**no');
    const fenced = editor('```\n**x⟨**\n```');
    expect(inlineFormatStates(fenced.view.state)).toEqual(NONE);
  });

  it('adjacent spans: only the one holding the caret comes off', () => {
    const e = editor('**a** **b⟨b** *c*');
    toggleInlineMark(e.view, '**');
    expect(e.text()).toBe('**a** bb *c*');
    expect(html(e.text())).toBe('<p><strong>a</strong> bb <em>c</em></p>\n');
  });

  it('nested formatting: each command removes only its own layer', () => {
    for (const [marked, mark, expected, rendered] of [
      ['***imp⟨ort***', '**', '*import*', '<p><em>import</em></p>\n'],
      ['***imp⟨ort***', '*', '**import**', '<p><strong>import</strong></p>\n'],
      ['**bold *ita⟨lic* bold**', '**', 'bold *italic* bold', '<p>bold <em>italic</em> bold</p>\n'],
      ['**bold *ita⟨lic* bold**', '*', '**bold italic bold**', '<p><strong>bold italic bold</strong></p>\n'],
      ['~~a **b⟨c** d~~', '~~', 'a **bc** d', '<p>a <strong>bc</strong> d</p>\n'],
      ['~~a **b⟨c** d~~', '**', '~~a bc d~~', null],
      ['[**li⟨nk**](https://example.com)', '**', '[link](https://example.com)', '<p><a href="https://example.com">link</a></p>\n'],
      ['**[li⟨nk](https://example.com)**', '**', '[link](https://example.com)', '<p><a href="https://example.com">link</a></p>\n'],
      ['**a `co⟨de` b**', '**', 'a `code` b', '<p>a <code>code</code> b</p>\n'],
      ['**a `co⟨de` b**', '`', '**a code b**', '<p><strong>a code b</strong></p>\n'],
    ]) {
      const e = editor(marked);
      toggleInlineMark(e.view, mark);
      expect(e.text(), `${marked} ${mark}`).toBe(expected);
      if (rendered) expect(html(e.text()), marked).toBe(rendered);
      expect(e.depth(), marked).toBe(1);
      e.undo();
      expect(e.text(), marked).toBe(marked.replace('⟨', ''));
      e.redo();
      expect(e.text(), marked).toBe(expected);
    }
  });

  it('shared delimiter runs: one layer comes off, the other keeps its marks', () => {
    const bold = editor('**bold *ital⟨ic***');
    toggleInlineMark(bold.view, '**');
    expect(bold.text()).toBe('bold *italic*');
    expect(html(bold.text())).toBe('<p>bold <em>italic</em></p>\n');
    const italic = editor('**bold *ital⟨ic***');
    toggleInlineMark(italic.view, '*');
    expect(italic.text()).toBe('**bold italic**');
    expect(html(italic.text())).toBe('<p><strong>bold italic</strong></p>\n');
  });

  it('a removal that would let literal marks around it pair is declined, untouched', () => {
    // Without the bold marks, the literal `*` inside and the one after would
    // pair into new emphasis (`a*bc*`).
    const source = '**a*b**c*';
    expect(html(source)).toBe('<p><strong>a*b</strong>c*</p>\n');
    const e = editor('**a*⟨b**c*');
    const before = e.view.state;
    toggleInlineMark(e.view, '**');
    expect(e.view.state).toBe(before);
    expect(e.text()).toBe(source);
    expect(e.depth()).toBe(0);
    // Its toolbar state still reads it as Bold.
    expect(inlineFormatStates(before).bold).toBe('active');
  });

  it('inline code: longer fences, embedded backticks and padding', () => {
    const fenced = editor('``a`b⟨c``');
    toggleInlineMark(fenced.view, '`');
    expect(fenced.text()).toBe('a`bc');
    expect(caretAt(fenced)).toBe(3);
    // Padding that held an edge backtick goes with the span.
    const padded = editor('``` `x⟨`` ```');
    toggleInlineMark(padded.view, '`');
    expect(padded.text()).toBe('`x``');
    expect(html(padded.text())).toBe('<p>`x``</p>\n');
  });

  it('inline code whose freed text would read as Markdown is declined, untouched', () => {
    for (const marked of ['a `*st⟨ar*` b', 'a `**bo⟨ld**` b', 'a `[x](ht⟨tp://y)` b', 'a `&am⟨p;` b', 'a `\\*e⟨sc` b']) {
      const e = editor(marked);
      const before = e.view.state;
      toggleInlineMark(e.view, '`');
      expect(e.view.state, marked).toBe(before);
      expect(e.depth(), marked).toBe(0);
    }
    // Formatting characters that stay literal text unwrap.
    const literal = editor('a `2 * 3 = ⟨6` b');
    toggleInlineMark(literal.view, '`');
    expect(literal.text()).toBe('a 2 * 3 = 6 b');
    expect(html(literal.text())).toBe('<p>a 2 * 3 = 6 b</p>\n');
  });
});

describe('UX-WP02-A C: several selections', () => {
  it('independent spans each come off, in one transaction and one Undo', () => {
    const e = multi('**aa** x **bb**', [[3, 3], [12, 12]]);
    toggleInlineMark(e.view, '**');
    expect(e.text()).toBe('aa x bb');
    expect(e.dispatched).toHaveLength(1);
    expect(e.view.state.selection.ranges.map((range) => range.head)).toEqual([1, 6]);
    expect(e.depth()).toBe(1);
    e.undo();
    expect(e.text()).toBe('**aa** x **bb**');
  });

  it('several selections in one span remove it once; all stay, with the primary and direction', () => {
    let state = EditorState.create({
      doc: '**abcd** e',
      selection: EditorSelection.create([EditorSelection.cursor(3), EditorSelection.range(6, 4)], 1),
      extensions: [history(), markdown({ base: markdownLanguage }), EditorState.allowMultipleSelections.of(true)],
    });
    const dispatched = [];
    const view = { get state() { return state; }, dispatch(spec) { dispatched.push(spec); state = state.update(spec).state; }, focus() {} };
    toggleInlineMark(view, '**');
    expect(state.doc.toString()).toBe('abcd e');
    expect(dispatched).toHaveLength(1);
    expect(state.selection.ranges).toHaveLength(2);
    expect(state.selection.mainIndex).toBe(1);
    expect(state.selection.ranges[0].head).toBe(1);
    expect([state.selection.ranges[1].anchor, state.selection.ranges[1].head]).toEqual([4, 2]);
    expect(undoDepth(state)).toBe(1);
    undo(view);
    expect(state.doc.toString()).toBe('**abcd** e');
  });

  it('formatted and plain selections each toggle, as before, in one transaction', () => {
    const e = multi('**aa** cc', [[3, 3], [7, 9]]);
    toggleInlineMark(e.view, '**');
    expect(e.text()).toBe('aa **cc**');
    expect(e.selections()).toEqual(['', 'cc']);
    expect(e.dispatched).toHaveLength(1);
  });

  it('conflicting edits (a removal meeting another selection’s marks) are refused whole', () => {
    const e = multi('**aa**bb', [[3, 3], [6, 8]]);
    toggleInlineMark(e.view, '**');
    expect(e.text()).toBe('**aa**bb');
    expect(e.dispatched).toHaveLength(0);
    expect(e.depth()).toBe(0);
    expect(e.selections()).toEqual(['', 'bb']);
  });
});

describe('UX-WP02-A D: toolbar states', () => {
  const states = (marked) => inlineFormatStates(editor(marked).view.state);
  const multiStates = (doc, ranges) => inlineFormatStates(multi(doc, ranges).view.state);

  it('inactive, active and mixed', () => {
    expect(states('plain ⟨text')).toEqual(NONE);
    expect(states('a **bo⟨ld** b').bold).toBe('active');
    expect(states('a **⟨bo⟩ld** b').bold).toBe('active');
    expect(states('a ⟨**bold**⟩ b').bold).toBe('active');
    expect(states('⟨a **bold**⟩ b').bold).toBe('mixed');
    expect(states('a ~~st⟨rike~~').strikethrough).toBe('active');
    expect(states('a `co⟨de`').code).toBe('active');
    expect(states('a `code` ⟨b⟩').code).toBe('inactive');
    // Whitespace at a selection's edge, which commands leave outside marks.
    expect(states('⟨**bold** ⟩b').bold).toBe('active');
  });

  it('nested formats are all active; literal contexts are not', () => {
    expect(states('***b⟨i***')).toMatchObject({ bold: 'active', italic: 'active', strikethrough: 'inactive' });
    expect(states('~~**a *b⟨c* d**~~')).toEqual({ bold: 'active', italic: 'active', strikethrough: 'active', code: 'inactive' });
    expect(states('![**al⟨t**](x.png)').bold).toBe('inactive');
    expect(states('    **ind⟨ented**').bold).toBe('inactive');
  });

  it('span edges: before or after the marks is outside, inside them is in', () => {
    expect(states('⟨**ab** c').bold).toBe('inactive');
    expect(states('**ab**⟨ c').bold).toBe('inactive');
    expect(states('**⟨ab** c').bold).toBe('active');
    expect(states('**ab⟨** c').bold).toBe('active');
  });

  it('several selections that disagree are mixed; that agree, agree', () => {
    expect(multiStates('**aa** cc', [[3, 3], [8, 8]]).bold).toBe('mixed');
    expect(multiStates('**aa** **cc**', [[3, 3], [10, 10]]).bold).toBe('active');
    expect(multiStates('aa cc', [[1, 1], [4, 4]]).bold).toBe('inactive');
  });

  it('reading states changes neither the document, the selection nor history', () => {
    const e = editor('**a⟨b**');
    const before = e.view.state;
    inlineFormatStates(before);
    expect(e.view.state).toBe(before);
    expect(e.depth()).toBe(0);
  });
});

describe('UX-WP02-A E: transactions', () => {
  it('a backward partial selection stays backward over the same text', () => {
    const e = editor('x **important** y');
    e.view.dispatch({ selection: EditorSelection.single(10, 4) });
    toggleInlineMark(e.view, '**');
    expect(e.text()).toBe('x important y');
    const { anchor, head } = e.view.state.selection.main;
    expect([anchor, head]).toEqual([8, 2]);
    e.undo();
    expect(e.text()).toBe('x **important** y');
    expect(e.depth()).toBe(0);
  });

  it('a declined command dispatches nothing and adds no Undo step', () => {
    const e = editor('a `*st⟨ar*` b');
    const before = e.view.state;
    toggleInlineMark(e.view, '`');
    expect(e.view.state).toBe(before);
    expect(e.depth()).toBe(0);
  });
});

// UX-WP02-A corrections: literal text, fully formatted selections, merged
// carets. (A parse that is not ready is covered in
// notes-editor-codemirror-parse.test.js.)
describe('UX-WP02-A-F1: text shown literally is never formatted or unformatted', () => {
  it('exact, content, partial and caret selections in an image’s alt text are declined', () => {
    const cases = [];
    for (const mark of ['**', '*', '~~', '`']) {
      const wrapped = `${mark}alt${mark}`;
      cases.push(
        [`![⟨${wrapped}⟩](x.png)`, mark],
        [`![${mark}⟨alt⟩${mark}](x.png)`, mark],
        [`![${mark}a⟨l⟩t${mark}](x.png)`, mark],
        [`![${mark}a⟨lt${mark}](x.png)`, mark],
        ['![⟨alt⟩](x.png)', mark],
        ['![a⟨lt](x.png)', mark],
      );
    }
    for (const [marked, mark] of cases) {
      const e = editor(marked);
      const before = e.view.state;
      toggleInlineMark(e.view, mark);
      expect(e.view.state, `${marked} ${mark}`).toBe(before);
      expect(e.depth(), marked).toBe(0);
    }
  });

  it('a whole image can still be formatted, and text beside it', () => {
    const whole = editor('⟨![alt](x.png)⟩');
    toggleInlineMark(whole.view, '**');
    expect(whole.text()).toBe('**![alt](x.png)**');
    const beside = editor('![alt](x.png) ⟨word⟩');
    toggleInlineMark(beside.view, '*');
    expect(beside.text()).toBe('![alt](x.png) *word*');
  });
});

describe('UX-WP02-A-F2: a selection whose text is all formatted removes every span it reaches', () => {
  it('Bold over two spans and the space between removes both, as one Undo', () => {
    const e = editor('⟨**a** **b**⟩');
    expect(inlineFormatStates(e.view.state).bold).toBe('active');
    toggleInlineMark(e.view, '**');
    expect(e.text()).toBe('a b');
    expect(e.selected()).toBe('a b');
    expect(e.depth()).toBe(1);
    e.undo();
    expect(e.text()).toBe('**a** **b**');
    e.redo();
    expect(e.text()).toBe('a b');
  });

  it('a selection reaching into the second span’s marks removes it too', () => {
    const e = multi('**a** **b**', [[2, 8]]);
    expect(inlineFormatStates(e.view.state).bold).toBe('active');
    toggleInlineMark(e.view, '**');
    expect(e.text()).toBe('a b');
    expect(e.selections()).toEqual(['a ']);
    expect(e.dispatched).toHaveLength(1);
  });

  it('Italic, Strikethrough and Inline code do the same; other formatting stays', () => {
    for (const [marked, mark, expected] of [
      ['⟨*a* *b*⟩', '*', 'a b'],
      ['⟨~~a~~ ~~b~~⟩', '~~', 'a b'],
      ['⟨`a` `b`⟩', '`', 'a b'],
      ['x ⟨**a** **_b_**⟩ y', '**', 'x a _b_ y'],
    ]) {
      const e = editor(marked);
      toggleInlineMark(e.view, mark);
      expect(e.text(), marked).toBe(expected);
      expect(e.depth(), marked).toBe(1);
    }
  });

  it('a selection with unformatted text still adds the formatting', () => {
    const e = editor('⟨**a** b⟩');
    expect(inlineFormatStates(e.view.state).bold).toBe('mixed');
    toggleInlineMark(e.view, '**');
    expect(e.text()).not.toBe('a b');
  });

  it('two carets in touching spans remove both', () => {
    const e = multi('**a**__b__', [[3, 3], [8, 8]]);
    toggleInlineMark(e.view, '**');
    expect(e.text()).toBe('ab');
    expect(e.view.state.selection.ranges.map((range) => range.head)).toEqual([1, 2]);
    expect(e.dispatched).toHaveLength(1);
  });
});

describe('UX-WP02-A-F3: selections that would merge are declined', () => {
  it('two carets mapping to one position leave everything as it was', () => {
    let state = EditorState.create({
      doc: '**ab**',
      selection: EditorSelection.create([EditorSelection.cursor(1), EditorSelection.cursor(2)], 1),
      extensions: [history(), markdown({ base: markdownLanguage }), EditorState.allowMultipleSelections.of(true)],
    });
    const before = state;
    const view = { get state() { return state; }, dispatch(spec) { state = state.update(spec).state; }, focus() {} };
    toggleInlineMark(view, '**');
    expect(state).toBe(before);
    expect(undoDepth(state)).toBe(0);
  });
});

// UX-WP02-A-F2 (individual spans): selections whose removals share parsed
// spans remove each span once, and every selection keeps its own mapping.
describe('UX-WP02-A-F2: shared spans come off once for every selection', () => {
  // ranges: [anchor, head] pairs; `main` is the primary index.
  function multiMain(doc, ranges, main) {
    let state = EditorState.create({
      doc,
      selection: EditorSelection.create(ranges.map(([anchor, head]) => EditorSelection.range(anchor, head)), main),
      extensions: [history(), markdown({ base: markdownLanguage }), EditorState.allowMultipleSelections.of(true)],
    });
    const dispatched = [];
    const view = { get state() { return state; }, dispatch(spec) { dispatched.push(spec); state = state.update(spec).state; }, focus() {} };
    return {
      view,
      dispatched,
      text: () => state.doc.toString(),
      pairs: () => state.selection.ranges.map((range) => [range.anchor, range.head]),
      main: () => state.selection.mainIndex,
      depth: () => undoDepth(state),
    };
  }

  it('the reported case: a caret in one span and a backward primary range over both', () => {
    const e = multiMain('**abc** **def**', [[3, 3], [12, 4]], 1);
    expect(inlineFormatStates(e.view.state).bold).toBe('active');
    toggleInlineMark(e.view, '**');
    expect(e.text()).toBe('abc def');
    expect(e.pairs()).toEqual([[1, 1], [6, 2]]);
    expect(e.main()).toBe(1);
    expect(e.dispatched).toHaveLength(1);
    expect(e.depth()).toBe(1);
    // Undo restores the source and every selection; Redo the same change.
    undo(e.view);
    expect(e.text()).toBe('**abc** **def**');
    expect(e.pairs()).toEqual([[3, 3], [12, 4]]);
    expect(e.main()).toBe(1);
    expect(e.depth()).toBe(0);
    redo(e.view);
    expect(e.text()).toBe('abc def');
    expect(e.pairs()).toEqual([[1, 1], [6, 2]]);
    expect(e.main()).toBe(1);
  });

  it('the same with the caret primary and the range forward', () => {
    const e = multiMain('**abc** **def**', [[3, 3], [4, 12]], 0);
    toggleInlineMark(e.view, '**');
    expect(e.text()).toBe('abc def');
    expect(e.pairs()).toEqual([[1, 1], [2, 6]]);
    expect(e.main()).toBe(0);
  });

  it('subsets sharing one or more spans, from either side, chained through a third', () => {
    // A range reaching all three spans; a caret in the last one, after it.
    const last = multiMain('**ab** **cd** **ef**', [[4, 16], [17, 17]], 0);
    toggleInlineMark(last.view, '**');
    expect(last.text()).toBe('ab cd ef');
    expect(last.pairs()).toEqual([[2, 6], [7, 7]]);
    expect(last.main()).toBe(0);
    // Two ranges sharing the middle span: [first, middle] and [middle, last].
    const middle = multiMain('**ab** **cd** **ef**', [[3, 9], [10, 17]], 1);
    toggleInlineMark(middle.view, '**');
    expect(middle.text()).toBe('ab cd ef');
    expect(middle.pairs()).toEqual([[1, 3], [4, 7]]);
    expect(middle.main()).toBe(1);
    // Caret in the first, a range over the last two, and a range over all:
    // the first two share nothing until the third joins them.
    const chained = multiMain('**ab** **cd** **ef** **gh**', [[3, 3], [9, 17], [18, 24]], 2);
    toggleInlineMark(chained.view, '**');
    expect(chained.text()).toBe('ab cd ef gh');
    expect(chained.pairs()).toEqual([[1, 1], [3, 7], [8, 10]]);
    expect(chained.main()).toBe(2);
    expect(chained.dispatched).toHaveLength(1);
  });

  it('Italic, Strikethrough and Inline code share spans the same way', () => {
    for (const [doc, mark, ranges, expected, pairs] of [
      ['*abc* *def*', '*', [[2, 2], [9, 3]], 'abc def', [[1, 1], [6, 2]]],
      ['~~abc~~ ~~def~~', '~~', [[3, 3], [12, 4]], 'abc def', [[1, 1], [6, 2]]],
      ['`abc` `def`', '`', [[2, 2], [9, 3]], 'abc def', [[1, 1], [6, 2]]],
    ]) {
      const e = multiMain(doc, ranges, 1);
      toggleInlineMark(e.view, mark);
      expect(e.text(), doc).toBe(expected);
      expect(e.pairs(), doc).toEqual(pairs);
      expect(e.main(), doc).toBe(1);
      expect(e.depth(), doc).toBe(1);
    }
  });

  it('Inline code freed into other formatting is still refused', () => {
    // The same shape with plain text comes off.
    const plain = multiMain('`xa` `bx`', [[2, 2], [8, 3]], 1);
    toggleInlineMark(plain.view, '`');
    expect(plain.text()).toBe('xa bx');
    // Freed, `*a b*` would read as emphasis: nothing is made.
    const e = multiMain('`*a` `b*`', [[2, 2], [8, 3]], 1);
    const before = e.view.state;
    toggleInlineMark(e.view, '`');
    expect(e.view.state).toBe(before);
    expect(e.depth()).toBe(0);
  });

  it('shared spans whose selections would collide are declined whole', () => {
    // Without the second caret, the shared removal is made.
    const ok = multiMain('**abc** **def**', [[1, 1], [3, 12]], 1);
    toggleInlineMark(ok.view, '**');
    expect(ok.text()).toBe('abc def');
    expect(ok.pairs()).toEqual([[0, 0], [1, 6]]);
    // Both carets land at 0 once the marks go: CodeMirror would merge them.
    const e = multiMain('**abc** **def**', [[1, 1], [2, 2], [3, 12]], 2);
    const before = e.view.state;
    toggleInlineMark(e.view, '**');
    expect(e.view.state).toBe(before);
    expect(e.dispatched).toHaveLength(0);
    expect(e.depth()).toBe(0);
  });

  it('a shared removal meeting another selection’s new marks is declined whole', () => {
    const e = multiMain('**ab** **cd**ef', [[3, 3], [4, 10], [13, 15]], 1);
    const before = e.view.state;
    toggleInlineMark(e.view, '**');
    expect(e.view.state).toBe(before);
    expect(e.dispatched).toHaveLength(0);
    expect(e.depth()).toBe(0);
  });
});

// UX-WP02-A-F3 (conflicting shared removals): selections sharing one parsed
// span must ask for the same cuts; when they disagree (one strips the
// padding, another keeps it) the command is declined whole, whatever the
// order or the primary.
describe('UX-WP02-A-F3: conflicting shared removal plans are declined', () => {
  // ranges: [anchor, head] pairs; `main` is the primary index.
  function multiMain(doc, ranges, main = 0) {
    let state = EditorState.create({
      doc,
      selection: EditorSelection.create(ranges.map(([anchor, head]) => EditorSelection.range(anchor, head)), main),
      extensions: [history(), markdown({ base: markdownLanguage }), EditorState.allowMultipleSelections.of(true)],
    });
    const dispatched = [];
    const view = { get state() { return state; }, dispatch(spec) { dispatched.push(spec); state = state.update(spec).state; }, focus() {} };
    return {
      view,
      dispatched,
      text: () => state.doc.toString(),
      pairs: () => state.selection.ranges.map((range) => [range.anchor, range.head]),
      main: () => state.selection.mainIndex,
      depth: () => undoDepth(state),
    };
  }

  function expectDeclined(doc, ranges, main, mark = '`') {
    const e = multiMain(doc, ranges, main);
    const before = e.view.state;
    const pairs = e.pairs();
    const primary = e.main();
    toggleInlineMark(e.view, mark);
    const label = `${doc} ${JSON.stringify(ranges)} main ${main}`;
    expect(e.view.state, label).toBe(before);
    expect(e.text(), label).toBe(doc);
    expect(e.pairs(), label).toEqual(pairs);
    expect(e.main(), label).toBe(primary);
    expect(e.dispatched, label).toHaveLength(0);
    expect(e.depth(), label).toBe(0);
  }

  const padded = 'a ` abc ` z';

  it('each reported selection alone removes the span by its own convention', () => {
    const content = multiMain(padded, [[4, 7]]);
    toggleInlineMark(content.view, '`');
    expect(content.text()).toBe('a abc z');
    for (const caret of [3, 8]) {
      const e = multiMain(padded, [[caret, caret]]);
      toggleInlineMark(e.view, '`');
      expect(e.text(), String(caret)).toBe('a  abc  z');
      expect(e.depth()).toBe(1);
    }
  });

  it('A: the content selection with a caret on either side is declined', () => {
    expectDeclined(padded, [[4, 7], [3, 3]], 0);
    expectDeclined(padded, [[4, 7], [8, 8]], 0);
  });

  it('B: neither the primary, the direction nor the order decides the outcome', () => {
    for (const caret of [3, 8]) {
      for (const main of [0, 1]) {
        expectDeclined(padded, [[4, 7], [caret, caret]], main);
        expectDeclined(padded, [[7, 4], [caret, caret]], main);
        expectDeclined(padded, [[caret, caret], [4, 7]], main);
      }
    }
    // Carets on both sides of the content selection.
    for (const main of [0, 1, 2]) expectDeclined(padded, [[3, 3], [4, 7], [8, 8]], main);
  });

  it('C: selections asking for identical removals still come off once', () => {
    // Inline code: a caret and a partial selection in a padded span both keep the padding.
    const code = multiMain(padded, [[3, 3], [5, 6]], 1);
    toggleInlineMark(code.view, '`');
    expect(code.text()).toBe('a  abc  z');
    expect(code.pairs()).toEqual([[2, 2], [4, 5]]);
    expect(code.main()).toBe(1);
    expect(code.dispatched).toHaveLength(1);
    expect(code.depth()).toBe(1);
    for (const [doc, mark, ranges, expected, pairs] of [
      ['**abcd**', '**', [[3, 3], [4, 5]], 'abcd', [[1, 1], [2, 3]]],
      ['*abcd*', '*', [[2, 2], [3, 4]], 'abcd', [[1, 1], [2, 3]]],
      ['~~abcd~~', '~~', [[3, 3], [4, 5]], 'abcd', [[1, 1], [2, 3]]],
      ['`abcd`', '`', [[2, 2], [3, 4]], 'abcd', [[1, 1], [2, 3]]],
    ]) {
      const e = multiMain(doc, ranges, 1);
      toggleInlineMark(e.view, mark);
      expect(e.text(), doc).toBe(expected);
      expect(e.pairs(), doc).toEqual(pairs);
      expect(e.main(), doc).toBe(1);
      expect(e.dispatched, doc).toHaveLength(1);
      expect(e.depth(), doc).toBe(1);
      undo(e.view);
      expect(e.text(), doc).toBe(doc);
      redo(e.view);
      expect(e.text(), doc).toBe(expected);
    }
  });

  it('D: a conflict joined in only through a third selection is still declined', () => {
    // Spans [2, 9) and [10, 17). The caret in the first and the content
    // selection in the second share nothing until the range reaching both
    // joins them; that range keeps the second span's padding, the content
    // selection strips it.
    const two = 'a ` abc ` ` def ` z';
    for (const main of [0, 1, 2]) {
      expectDeclined(two, [[4, 4], [5, 11], [12, 15]], main);
      expectDeclined(two, [[4, 4], [11, 5], [15, 12]], main);
    }
    // The same chain asking for the same cuts throughout comes off.
    const ok = multiMain(two, [[4, 4], [5, 11], [13, 13]], 1);
    toggleInlineMark(ok.view, '`');
    expect(ok.text()).toBe('a  abc   def  z');
    expect(ok.main()).toBe(1);
    expect(ok.dispatched).toHaveLength(1);
    expect(ok.depth()).toBe(1);
    undo(ok.view);
    expect(ok.text()).toBe(two);
  });
});

// UX-WP02-B: existing headings, lists, tasks and quotations are recognised from
// Markdown's parse wherever the caret or selection is, and their commands
// change or remove them whole; declined changes leave everything untouched.
// `blocks(doc, ranges, main)`: a real state with these selections ([anchor, head]).
function blocks(doc, ranges = [[0, 0]], main = 0) {
  let state = EditorState.create({
    doc,
    selection: EditorSelection.create(ranges.map(([anchor, head]) => EditorSelection.range(anchor, head)), main),
    extensions: [history(), markdown({ base: markdownLanguage }), EditorState.allowMultipleSelections.of(true)],
  });
  const dispatched = [];
  const view = {
    get state() { return state; },
    dispatch(spec) { dispatched.push(spec); state = state.update(spec).state; },
    focus() {},
  };
  return {
    view,
    dispatched,
    text: () => state.doc.toString(),
    ranges: () => state.selection.ranges.map(({ anchor, head }) => [anchor, head]),
    main: () => state.selection.mainIndex,
    states: () => blockFormatStates(state),
    undo: () => undo(view),
    redo: () => redo(view),
    depth: () => undoDepth(state),
  };
}
const pos = (text, needle, offset = 0) => {
  const index = text.indexOf(needle);
  if (index < 0) throw new Error(`no ${needle}`);
  return index + offset;
};
const caretIn = (doc, needle, offset = 0) => blocks(doc, [[pos(doc, needle, offset), pos(doc, needle, offset)]]);
// A declined command: false, nothing dispatched, no Undo step.
function expectDeclined(e, run) {
  const before = e.view.state;
  expect(run()).toBe(false);
  expect(e.view.state).toBe(before);
  expect(e.dispatched).toHaveLength(0);
  expect(e.depth()).toBe(0);
}

describe('UX-WP02-B A: headings are read from the parse and changed or removed whole', () => {
  it('a caret anywhere in a heading changes its level, keeping the caret on its text', () => {
    const doc = '## Chapter overview';
    const e = caretIn(doc, 'overview', 3);
    expect(e.states()).toMatchObject({ heading: 2, headingMixed: false });
    expect(setHeading(e.view, 3)).toBe(true);
    expect(e.text()).toBe('### Chapter overview');
    expect(e.ranges()).toEqual([[pos(doc, 'overview', 4), pos(doc, 'overview', 4)]]);
    expect(e.depth()).toBe(1);
    expect(e.states().heading).toBe(3);
    // A caret in the opening marks too.
    const marks = blocks(doc, [[1, 1]]);
    setHeading(marks.view, 1);
    expect(marks.text()).toBe('# Chapter overview');
  });

  it('a partial selection changes the heading and keeps the same text selected, forward and backward', () => {
    const doc = 'Intro\n\n## Chapter overview\n\nBody';
    const from = pos(doc, 'over');
    const forward = blocks(doc, [[from, from + 4]]);
    setHeading(forward.view, 3);
    expect(forward.text()).toBe('Intro\n\n### Chapter overview\n\nBody');
    expect(forward.ranges()).toEqual([[from + 1, from + 5]]);
    const backward = blocks(doc, [[from + 4, from]]);
    setHeading(backward.view, 1);
    expect(backward.text()).toBe('Intro\n\n# Chapter overview\n\nBody');
    expect(backward.ranges()).toEqual([[from + 3, from - 1]]);
  });

  it('choosing the current level, or Paragraph, makes the heading text again', () => {
    const same = caretIn('## Chapter overview', 'Chapter', 2);
    setHeading(same.view, 2);
    expect(same.text()).toBe('Chapter overview');
    expect(same.ranges()).toEqual([[2, 2]]);
    expect(same.states()).toMatchObject({ heading: 0, headingMixed: false });
    const paragraph = caretIn('## Chapter overview', 'overview');
    setHeading(paragraph.view, 0);
    expect(paragraph.text()).toBe('Chapter overview');
    expect(html(paragraph.text())).toBe('<p>Chapter overview</p>\n');
  });

  it('closing marks come off with the opening ones; changing the level keeps them', () => {
    const doc = '## Chapter overview ##';
    const removed = caretIn(doc, 'over');
    setHeading(removed.view, 0);
    expect(removed.text()).toBe('Chapter overview');
    const same = caretIn(doc, 'over');
    setHeading(same.view, 2);
    expect(same.text()).toBe('Chapter overview');
    const changed = caretIn(doc, 'over');
    setHeading(changed.view, 3);
    expect(changed.text()).toBe('### Chapter overview ##');
    expect(html(changed.text())).toBe('<h3>Chapter overview</h3>\n');
    // Spaces around closing marks, and closing marks of another length.
    const spaced = caretIn('#  Title   ####   ', 'Title');
    setHeading(spaced.view, 0);
    expect(spaced.text()).toBe('Title');
  });

  it('hashes that are content stay: escaped, inside words, or not a closing sequence', () => {
    for (const [source, plain] of [
      ['# Title \\#', 'Title \\#'],
      ['# C#', 'C#'],
      ['## Issue #5', 'Issue #5'],
      ['## a # b ##', 'a # b'],
      ['### #hashtag', '#hashtag'],
    ]) {
      const e = caretIn(source, source.slice(-1));
      setHeading(e.view, 0);
      expect(e.text(), source).toBe(plain);
      expect(html(e.text()), source).toBe(html(plain));
    }
    // `#5` is no heading: a heading is made in front of it.
    const literal = caretIn('#5 bolts', 'bolts');
    expect(literal.states().heading).toBe(0);
    setHeading(literal.view, 2);
    expect(literal.text()).toBe('## #5 bolts');
  });

  it('inline formatting inside a heading stays as written', () => {
    const doc = '## **Bold** and *soft* `code` [link](x) ##';
    const changed = caretIn(doc, 'soft');
    setHeading(changed.view, 1);
    expect(changed.text()).toBe('# **Bold** and *soft* `code` [link](x) ##');
    const removed = caretIn(doc, 'code');
    setHeading(removed.view, 0);
    expect(removed.text()).toBe('**Bold** and *soft* `code` [link](x)');
  });

  it('several lines: mixed levels all take the level chosen; all at that level come off', () => {
    const doc = '# One\n## Two\nThree';
    const e = blocks(doc, [[0, doc.length]]);
    expect(e.states()).toMatchObject({ heading: null, headingMixed: true, headingLevels: [0, 1, 2] });
    setHeading(e.view, 2);
    expect(e.text()).toBe('## One\n## Two\n## Three');
    expect(e.states()).toMatchObject({ heading: 2, headingMixed: false });
    setHeading(e.view, 2);
    expect(e.text()).toBe('One\nTwo\nThree');
    expect(e.depth()).toBe(2);
    // Paragraph takes every heading off and leaves text as it is.
    const p = blocks(doc, [[0, doc.length]]);
    setHeading(p.view, 0);
    expect(p.text()).toBe('One\nTwo\nThree');
  });

  it('Paragraph on text that is no heading changes nothing and records nothing', () => {
    for (const doc of ['Plain paragraph', '- item', '- [ ] task', '']) {
      const e = blocks(doc, [[doc.length, doc.length]]);
      expect(setHeading(e.view, 0), doc).toBe(true);
      expect(e.dispatched, doc).toHaveLength(0);
      expect(e.depth(), doc).toBe(0);
    }
  });

  it('Setext headings are declined untouched, from either line, at any level', () => {
    for (const doc of ['Title\n=====', 'Title\n-----', 'Intro\n\nTitle\n===\n\nBody']) {
      for (const offset of [pos(doc, 'Title', 2), doc.indexOf('=') >= 0 ? pos(doc, '=') : pos(doc, '-')]) {
        for (const level of [0, 1, 2, 3]) {
          const e = blocks(doc, [[offset, offset]]);
          expectDeclined(e, () => setHeading(e.view, level));
        }
      }
    }
    // A Setext heading reads as its level in the menu.
    expect(caretIn('Title\n===', 'Title').states().heading).toBe(1);
    expect(caretIn('Title\n---', 'Title').states().heading).toBe(2);
  });

  it('a removal that would make a Setext heading or join a list item is declined', () => {
    // `---` under the paragraph would underline it as a heading.
    const setext = caretIn('## Title\n---', 'Title');
    expectDeclined(setext, () => setHeading(setext.view, 0));
    // The paragraph would continue the list item above it.
    const joined = caretIn('- a\n## Title', 'Title');
    expectDeclined(joined, () => setHeading(joined.view, 0));
    // After a paragraph, the text joins that paragraph, as written before.
    const paragraph = caretIn('Intro\n## Title', 'Title');
    setHeading(paragraph.view, 0);
    expect(paragraph.text()).toBe('Intro\nTitle');
  });

  it('heading-like text in code or HTML is no heading, and is never changed', () => {
    for (const [doc, needle] of [['```\n# not\n```', 'not'], ['    # code', 'code'], ['<div>\n# x\n</div>', 'x']]) {
      const e = caretIn(doc, needle);
      expect(e.states().heading, doc).toBeNull();
      for (const level of [0, 2]) expectDeclined(e, () => setHeading(e.view, level));
    }
  });

  it('headings in quotes and list items keep their containers', () => {
    const quoted = caretIn('> ## Quoted', 'Quoted');
    setHeading(quoted.view, 3);
    expect(quoted.text()).toBe('> ### Quoted');
    setHeading(quoted.view, 0);
    expect(quoted.text()).toBe('> Quoted');
    setHeading(quoted.view, 1);
    expect(quoted.text()).toBe('> # Quoted');
    const item = caretIn('- Item', 'Item');
    setHeading(item.view, 2);
    expect(item.text()).toBe('- ## Item');
    setHeading(item.view, 2);
    expect(item.text()).toBe('- Item');
    // A task's text, a table or a rule is not made a heading.
    for (const doc of ['- [ ] task', '| a | b |\n| - | - |', '***']) {
      const e = blocks(doc, [[1, 1]]);
      expectDeclined(e, () => setHeading(e.view, 2));
    }
  });

  it('levels the menu does not offer are read as they are and can be changed or removed', () => {
    const e = caretIn('##### Deep', 'Deep');
    expect(e.states()).toMatchObject({ heading: 5, headingMixed: false, headingLevels: [5] });
    setHeading(e.view, 2);
    expect(e.text()).toBe('## Deep');
    const removed = caretIn('###### Deepest', 'Deepest');
    setHeading(removed.view, 0);
    expect(removed.text()).toBe('Deepest');
  });
});

describe('UX-WP02-B B: bulleted and numbered lists are read from the parse', () => {
  it('a caret in a bulleted item removes its marker, whichever marker it is', () => {
    for (const marker of ['-', '*', '+']) {
      const doc = `${marker} item text`;
      const e = caretIn(doc, 'text', 2);
      expect(e.states(), marker).toMatchObject({ bullet: 'active', ordered: 'inactive', task: 'inactive' });
      toggleList(e.view, 'bullet');
      expect(e.text(), marker).toBe('item text');
      expect(e.ranges()).toEqual([[pos('item text', 'text', 2), pos('item text', 'text', 2)]]);
      expect(e.states().bullet).toBe('inactive');
    }
  });

  it('a whole list comes off; the first item alone comes off; a later one alone would join the item above and is declined', () => {
    const doc = '- one\n- two\n- three';
    const all = blocks(doc, [[0, doc.length]]);
    toggleList(all.view, 'bullet');
    expect(all.text()).toBe('one\ntwo\nthree');
    const first = caretIn(doc, 'one');
    toggleList(first.view, 'bullet');
    expect(first.text()).toBe('one\n- two\n- three');
    for (const needle of ['two', 'three']) {
      const e = caretIn(doc, needle);
      expectDeclined(e, () => toggleList(e.view, 'bullet'));
    }
  });

  it('a numbered item is recognised from a caret; a whole numbered list comes off', () => {
    for (const doc of ['1. one\n2. two', '1) one\n2) two', '7. one\n8. two']) {
      const caret = caretIn(doc, 'two', 1);
      expect(caret.states(), doc).toMatchObject({ ordered: 'active', bullet: 'inactive' });
      const all = blocks(doc, [[0, doc.length]]);
      toggleList(all.view, 'ordered');
      expect(all.text(), doc).toBe('one\ntwo');
    }
    // Taking the first number off alone would join the next item to the text.
    const first = caretIn('1. one\n2. two', 'one');
    expectDeclined(first, () => toggleList(first.view, 'ordered'));
  });

  it('conversions keep the items, their text and inline formatting', () => {
    const bullets = '- **one**\n- *two*';
    const toOrdered = blocks(bullets, [[0, bullets.length]]);
    toggleList(toOrdered.view, 'ordered');
    expect(toOrdered.text()).toBe('1. **one**\n2. *two*');
    toggleList(toOrdered.view, 'bullet');
    expect(toOrdered.text()).toBe('- **one**\n- *two*');
    // From a caret: the item it is in, not the marker's characters.
    const caret = caretIn('* one\n* two', 'two', 1);
    toggleList(caret.view, 'ordered');
    expect(caret.text()).toBe('* one\n1. two');
  });

  it('new numbers follow the numbered item before them; existing numbers stay', () => {
    const doc = '3. three\nfour\n- five';
    const e = blocks(doc, [[0, doc.length]]);
    expect(e.states().ordered).toBe('mixed');
    toggleList(e.view, 'ordered');
    expect(e.text()).toBe('3. three\n4. four\n5. five');
    const paren = blocks('1) one\ntwo', [[0, 10]]);
    toggleList(paren.view, 'ordered');
    expect(paren.text()).toBe('1) one\n2) two');
    const plain = blocks('one\ntwo', [[0, 7]]);
    toggleList(plain.view, 'ordered');
    expect(plain.text()).toBe('1. one\n2. two');
  });

  it('existing items keep their marker when others join; plain lines become items', () => {
    const doc = '* kept\nadded';
    const e = blocks(doc, [[0, doc.length]]);
    expect(e.states().bullet).toBe('mixed');
    toggleList(e.view, 'bullet');
    expect(e.text()).toBe('* kept\n- added');
    expect(e.states().bullet).toBe('active');
  });

  it('a caret in an item’s continuation line is in the item; a lazy line is a line of its own', () => {
    const doc = '- first\n  more';
    const e = caretIn(doc, 'more');
    expect(e.states().bullet).toBe('active');
    toggleList(e.view, 'bullet');
    expect(e.text()).toBe('first\n  more');
    const lazy = caretIn('- first\nlazy', 'lazy');
    // UX-WP02-B-F3: the lazy line is in the item's paragraph, without a
    // marker of its own: mixed, never inactive. The command makes it an item.
    expect(lazy.states().bullet).toBe('mixed');
    toggleList(lazy.view, 'bullet');
    expect(lazy.text()).toBe('- first\n- lazy');
  });

  it('nested lists: a nested item is its own; an item with nested items is declined', () => {
    const doc = '- parent\n  - child';
    const child = caretIn(doc, 'child');
    toggleList(child.view, 'ordered');
    expect(child.text()).toBe('- parent\n  1. child');
    const parent = caretIn(doc, 'parent');
    expectDeclined(parent, () => toggleList(parent.view, 'bullet'));
    const parentOrdered = caretIn(doc, 'parent');
    expectDeclined(parentOrdered, () => toggleList(parentOrdered.view, 'ordered'));
    // A task box changes no column: added to the parent, the child stays nested.
    const task = caretIn(doc, 'parent');
    toggleList(task.view, 'task');
    expect(task.text()).toBe('- [ ] parent\n  - child');
  });

  it('rules, escapes, code and punctuation are not list items', () => {
    for (const [doc, needle] of [
      ['* * *', '*'], ['- - -', '-'], ['\\- not', 'not'], ['    - code', 'code'], ['```\n- fenced\n```', 'fenced'],
      ['a - b', 'b'], ['<div>\n- html\n</div>', 'html'],
    ]) {
      expect(caretIn(doc, needle).states(), doc).toMatchObject({ bullet: 'inactive', ordered: 'inactive', task: 'inactive' });
    }
    for (const [doc, needle] of [['```\n- fenced\n```', 'fenced'], ['    - code', 'code']]) {
      const e = caretIn(doc, needle);
      for (const kind of ['bullet', 'ordered', 'task']) expectDeclined(e, () => toggleList(e.view, kind));
    }
  });

  it('a selection ending at the next line’s start takes only the lines it covers', () => {
    const doc = '- one\n- two\n\nthree';
    const e = blocks(doc, [[0, pos(doc, 'three') - 1]]);
    toggleList(e.view, 'bullet');
    expect(e.text()).toBe('one\ntwo\n\nthree');
    // UX-WP02-B-F3: `three` continues item `two` lazily; taking the items off
    // would take it out of the list though it is not selected: declined.
    const lazyDoc = '- one\n- two\nthree';
    const lazy = blocks(lazyDoc, [[0, pos(lazyDoc, 'three')]]);
    expectDeclined(lazy, () => toggleList(lazy.view, 'bullet'));
  });

  it('lists in quotes keep the quote', () => {
    const doc = '> - one\n> - two';
    const e = blocks(doc, [[0, doc.length]]);
    expect(e.states()).toMatchObject({ bullet: 'active', quote: 'active' });
    toggleList(e.view, 'ordered');
    expect(e.text()).toBe('> 1. one\n> 2. two');
    toggleList(e.view, 'ordered');
    expect(e.text()).toBe('> one\n> two');
    toggleList(e.view, 'bullet');
    expect(e.text()).toBe('> - one\n> - two');
  });
});

describe('UX-WP02-B C: task lists keep each task’s state and spelling', () => {
  it('ordinary lines join existing tasks, which stay exactly as written', () => {
    const doc = '- [x] Prepare assets\n- [ ] Review captions\nPublish release';
    const e = blocks(doc, [[0, doc.length]]);
    expect(e.states().task).toBe('mixed');
    expect(toggleList(e.view, 'task')).toBe(true);
    expect(e.text()).toBe('- [x] Prepare assets\n- [ ] Review captions\n- [ ] Publish release');
    expect(e.states().task).toBe('active');
    expect(e.depth()).toBe(1);
    // Every line a task: the whole prefix comes off, no bullet left behind.
    toggleList(e.view, 'task');
    expect(e.text()).toBe('Prepare assets\nReview captions\nPublish release');
    expect(e.depth()).toBe(2);
    e.undo();
    expect(e.text()).toBe('- [x] Prepare assets\n- [ ] Review captions\n- [ ] Publish release');
    e.undo();
    expect(e.text()).toBe(doc);
    e.redo();
    expect(e.text()).toBe('- [x] Prepare assets\n- [ ] Review captions\n- [ ] Publish release');
  });

  it('checked, unchecked and uppercase boxes, and their markers and spacing, are kept', () => {
    const doc = '* [X] shipped\n+   [ ] open\n-\t[x] tabbed\nplain';
    const e = blocks(doc, [[0, doc.length]]);
    toggleList(e.view, 'task');
    expect(e.text()).toBe('* [X] shipped\n+   [ ] open\n-\t[x] tabbed\n- [ ] plain');
    toggleList(e.view, 'task');
    expect(e.text()).toBe('shipped\nopen\ntabbed\nplain');
  });

  it('a caret in a task’s text removes the task’s whole prefix', () => {
    const e = caretIn('- [x] Prepare assets', 'assets');
    expect(e.states()).toMatchObject({ task: 'active', bullet: 'inactive' });
    toggleList(e.view, 'task');
    expect(e.text()).toBe('Prepare assets');
    expect(e.ranges()).toEqual([[pos('Prepare assets', 'assets'), pos('Prepare assets', 'assets')]]);
  });

  it('bracket text that is not a task box is not a task', () => {
    for (const doc of ['- [x]', '[x] not a task', '- [link](x)', '- \\[x] escaped', '`- [x] code`']) {
      expect(blocks(doc, [[doc.length, doc.length]]).states().task, doc).toBe('inactive');
    }
    // `- [x]` alone is a bulleted item whose text is `[x]`.
    expect(blocks('- [x]', [[5, 5]]).states().bullet).toBe('active');
  });

  it('conversions between tasks and other lists keep the text and only change what was asked', () => {
    const cases = [
      ['- [x] done', 'bullet', '- done'],
      ['* [ ] open', 'bullet', '* open'],
      ['- [x] done', 'ordered', '1. done'],
      ['1. [x] done', 'ordered', '1. done'],
      ['1. [x] done', 'bullet', '- done'],
      ['- item', 'task', '- [ ] item'],
      ['*   item', 'task', '*   [ ] item'],
      ['1. item', 'task', '- [ ] item'],
    ];
    for (const [doc, kind, result] of cases) {
      const e = blocks(doc, [[doc.length, doc.length]]);
      toggleList(e.view, kind);
      expect(e.text(), `${doc} → ${kind}`).toBe(result);
      expect(e.depth()).toBe(1);
    }
  });

  it('tasks in code are no tasks and are never changed', () => {
    const doc = '```\n- [ ] fenced\n```';
    const e = caretIn(doc, 'fenced');
    expect(e.states().task).toBe('inactive');
    expectDeclined(e, () => toggleList(e.view, 'task'));
  });
});

describe('UX-WP02-B D: quotations are read from the parse', () => {
  it('a caret or partial selection anywhere in a quoted line removes its marker', () => {
    const doc = '> Quoted **text**';
    const e = caretIn(doc, 'text', 2);
    expect(e.states().quote).toBe('active');
    toggleQuote(e.view);
    expect(e.text()).toBe('Quoted **text**');
    expect(e.ranges()).toEqual([[pos('Quoted **text**', 'text', 2), pos('Quoted **text**', 'text', 2)]]);
    expect(e.states().quote).toBe('inactive');
    const partial = blocks(doc, [[pos(doc, 'uot'), pos(doc, 'uot') + 3]]);
    toggleQuote(partial.view);
    expect(partial.text()).toBe('Quoted **text**');
    expect(partial.ranges()).toEqual([[1, 4]]);
  });

  it('a whole quotation comes off; one a lazy line continues is declined (UX-WP02-B-F3)', () => {
    const doc = '> one\n> two';
    const all = blocks(doc, [[0, doc.length]]);
    toggleQuote(all.view);
    expect(all.text()).toBe('one\ntwo');
    // The unselected lazy line is in the quote: taking the `>` off would take
    // it out with no edit of its own.
    const lazy = caretIn('> quoted\nlazy', 'quoted');
    expectDeclined(lazy, () => toggleQuote(lazy.view));
    // The lazy line is in the quote without a `>` of its own: mixed. Quoting
    // it gives it its own `>`, as before.
    const own = caretIn('> quoted\nlazy', 'lazy');
    expect(own.states().quote).toBe('mixed');
    toggleQuote(own.view);
    expect(own.text()).toBe('> quoted\n> lazy');
  });

  it('quoting a mixed selection quotes only the lines not quoted yet', () => {
    const doc = '> kept\nadded';
    const e = blocks(doc, [[0, doc.length]]);
    expect(e.states().quote).toBe('mixed');
    toggleQuote(e.view);
    expect(e.text()).toBe('> kept\n> added');
    expect(e.states().quote).toBe('active');
  });

  it('greater-than signs that are no quotation are not one', () => {
    for (const [doc, needle] of [['a > b', 'b'], ['\\> escaped', 'escaped'], ['```\n> fenced\n```', 'fenced'], ['    > code', 'code']]) {
      expect(caretIn(doc, needle).states().quote, doc).toBe('inactive');
    }
    // Quoting one line of a code block would change the code: declined.
    const fenced = caretIn('```\n> fenced\n```', 'fenced');
    expectDeclined(fenced, () => toggleQuote(fenced.view));
  });

  it('a nested quotation loses its outer marker; a quote in a list item loses its own', () => {
    const nested = caretIn('> > deep', 'deep');
    toggleQuote(nested.view);
    expect(nested.text()).toBe('> deep');
    const inItem = caretIn('- > quoted', 'quoted');
    expect(inItem.states()).toMatchObject({ quote: 'active', bullet: 'active' });
    toggleQuote(inItem.view);
    expect(inItem.text()).toBe('- quoted');
  });

  it('a whole code block is quoted and unquoted as one construct; part of one is declined', () => {
    const doc = '```js\nconst a = 1;\n```';
    const e = blocks(doc, [[0, doc.length]]);
    toggleQuote(e.view);
    expect(e.text()).toBe('> ```js\n> const a = 1;\n> ```');
    toggleQuote(e.view);
    expect(e.text()).toBe(doc);
    const part = blocks('> ```\n> code\n> ```', [[8, 8]]);
    expectDeclined(part, () => toggleQuote(part.view));
  });

  it('Setext headings and splits that would change neighbouring lines are declined', () => {
    const setext = caretIn('Title\n===', 'Title');
    expectDeclined(setext, () => toggleQuote(setext.view));
    // Quoting a table's header alone would end the table.
    const table = caretIn('| a | b |\n| - | - |\n| 1 | 2 |', 'a');
    expectDeclined(table, () => toggleQuote(table.view));
  });
});

describe('UX-WP02-B E: toolbar states', () => {
  it('active, inactive and mixed for each block control', () => {
    expect(caretIn('plain', 'ain').states()).toEqual({
      quote: 'inactive', bullet: 'inactive', ordered: 'inactive', task: 'inactive', heading: 0, headingMixed: false, headingLevels: [0],
    });
    const doc = '- a\n1. b\n- [ ] c\n> d';
    const all = blocks(doc, [[0, doc.length]]);
    expect(all.states()).toMatchObject({ quote: 'mixed', bullet: 'mixed', ordered: 'mixed', task: 'mixed', heading: 0 });
  });

  it('several selections agree, or are mixed when they disagree', () => {
    const doc = '- a\n- b\nplain\n## Head';
    const agree = blocks(doc, [[2, 2], [6, 6]]);
    expect(agree.states().bullet).toBe('active');
    const disagree = blocks(doc, [[2, 2], [pos(doc, 'plain'), pos(doc, 'plain')]]);
    expect(disagree.states().bullet).toBe('mixed');
    const headings = blocks(doc, [[2, 2], [pos(doc, 'Head'), pos(doc, 'Head')]]);
    expect(headings.states()).toMatchObject({ heading: null, headingMixed: true, headingLevels: [0, 2] });
  });

  it('code, tables and rules mark no heading level', () => {
    for (const doc of ['```\ncode\n```', '| a | b |\n| - | - |', '***']) {
      expect(blocks(doc, [[1, 1]]).states(), doc).toMatchObject({ heading: null, headingMixed: false, headingLevels: [] });
    }
  });

  it('a blank line between lines read as the commands read it: only when nothing else is selected', () => {
    const doc = '- a\n\n- b';
    expect(blocks(doc, [[0, doc.length]]).states().bullet).toBe('active');
    expect(blocks(doc, [[4, 4]]).states()).toMatchObject({ bullet: 'inactive', heading: 0 });
  });

  it('reading states changes neither the document, the selection nor history', () => {
    const e = blocks('## a\n- b', [[1, 6]]);
    const before = e.view.state;
    e.states();
    expect(e.view.state).toBe(before);
    expect(e.depth()).toBe(0);
  });
});

describe('UX-WP02-B F: transactions and selections', () => {
  it('several carets in one item and one in another change each item once, as one Undo step', () => {
    const doc = '- alpha beta\n- gamma';
    const a1 = pos(doc, 'alpha', 2);
    const a2 = pos(doc, 'beta', 2);
    const g = pos(doc, 'gamma', 2);
    const e = blocks(doc, [[a1, a1], [a2, a2], [g, g]], 2);
    toggleList(e.view, 'task');
    expect(e.text()).toBe('- [ ] alpha beta\n- [ ] gamma');
    expect(e.ranges()).toEqual([[a1 + 4, a1 + 4], [a2 + 4, a2 + 4], [g + 8, g + 8]]);
    expect(e.main()).toBe(2);
    expect(e.depth()).toBe(1);
    e.undo();
    expect(e.text()).toBe(doc);
    expect(e.ranges()).toEqual([[a1, a1], [a2, a2], [g, g]]);
    expect(e.main()).toBe(2);
  });

  it('two selections in one heading change it once and keep their directions and the primary', () => {
    const doc = '## Alpha beta';
    const e = blocks(doc, [[pos(doc, 'beta', 3), pos(doc, 'beta')], [pos(doc, 'Al'), pos(doc, 'Al') + 2]], 0);
    setHeading(e.view, 1);
    expect(e.text()).toBe('# Alpha beta');
    expect(e.ranges()).toEqual([[2, 4], [pos(doc, 'beta', 2), pos(doc, 'beta', -1)]]);
    expect(e.main()).toBe(1);
  });

  it('selections that the change would merge are declined untouched', () => {
    // Two carets in the removed marks would land on one place.
    const heading = blocks('## Title', [[1, 1], [2, 2]]);
    expectDeclined(heading, () => setHeading(heading.view, 0));
    const quote = blocks('> > deep', [[0, 0], [1, 1]]);
    expectDeclined(quote, () => toggleQuote(quote.view));
    const list = blocks('- [x] done', [[1, 1], [3, 3]]);
    expectDeclined(list, () => toggleList(list.view, 'task'));
  });

  it('one refused line declines the whole command, with every selection kept', () => {
    const doc = '## Heading\nTitle\n===';
    const e = blocks(doc, [[3, 3], [pos(doc, 'Title'), pos(doc, 'Title')]], 1);
    expectDeclined(e, () => setHeading(e.view, 3));
    expect(e.ranges()).toEqual([[3, 3], [pos(doc, 'Title'), pos(doc, 'Title')]]);
    expect(e.main()).toBe(1);
  });

  it('a command with nothing to change dispatches nothing and records nothing', () => {
    const noop = blocks('Text', [[4, 4]]);
    expect(setHeading(noop.view, 0)).toBe(true);
    expect(noop.dispatched).toHaveLength(0);
    expect(noop.depth()).toBe(0);
  });

  it('each successful command is its own Undo step; Undo and Redo restore source, selection and states', () => {
    const doc = '## Title';
    const c = pos(doc, 'Title', 2);
    const e = blocks(doc, [[c, c]]);
    setHeading(e.view, 3);
    toggleList(e.view, 'bullet');
    toggleQuote(e.view);
    expect(e.text()).toBe('> - ### Title');
    expect(e.ranges()).toEqual([[c + 5, c + 5]]);
    expect(e.states()).toMatchObject({ quote: 'active', bullet: 'active', heading: 3 });
    expect(e.depth()).toBe(3);
    e.undo();
    expect(e.text()).toBe('- ### Title');
    expect(e.states()).toMatchObject({ quote: 'inactive', bullet: 'active', heading: 3 });
    e.undo();
    expect(e.text()).toBe('### Title');
    e.undo();
    expect(e.text()).toBe(doc);
    expect(e.ranges()).toEqual([[c, c]]);
    expect(e.states()).toMatchObject({ bullet: 'inactive', heading: 2 });
    e.redo();
    expect(e.text()).toBe('### Title');
    expect(e.ranges()).toEqual([[c + 1, c + 1]]);
  });
});

// UX-WP02-B-F1: an empty source line can still be a code block's (fenced,
// indented, unclosed), an HTML block's or a comment's content. No block command
// writes into it; ordinary blank lines are still formatted where that is safe.
describe('UX-WP02-B-F1: blank lines inside protected blocks are never formatted', () => {
  const COMMANDS = [
    ['Heading 2', (view) => setHeading(view, 2)],
    ['Quote', (view) => toggleQuote(view)],
    ['Bullet list', (view) => toggleList(view, 'bullet')],
    ['Numbered list', (view) => toggleList(view, 'ordered')],
    ['Task list', (view) => toggleList(view, 'task')],
  ];
  // Each source with the offset of a blank line inside its protected block.
  const PROTECTED = [
    ['fenced code', 'alpha\n\n```\ncode\n\nmore\n```\n\nomega', (doc) => doc.indexOf('code\n') + 5],
    ['tilde fence', '~~~\n\n~~~', () => 4],
    ['unclosed fence, last line', '```\nunclosed\n', (doc) => doc.length],
    ['fence in a list item', '- item\n\n  ```\n  x\n\n  y\n  ```', (doc) => doc.indexOf('x\n') + 2],
    ['indented code', '    a\n\n    b', () => 6],
    ['HTML block', '<pre>\na\n\nb\n</pre>', () => 8],
    ['HTML comment', '<!--\na\n\nb\n-->', () => 7],
  ];
  for (const [where, doc, offsetOf] of PROTECTED) {
    it(`${where}: every block command is declined untouched, with no Undo step`, () => {
      const at = offsetOf(doc);
      expect(doc[at - 1], where).toBe('\n');
      for (const [name, command] of COMMANDS) {
        const e = blocks(doc, [[at, at]]);
        expectDeclined(e, () => command(e.view));
        expect(e.ranges(), `${where} ${name}`).toEqual([[at, at]]);
        expect(e.text(), `${where} ${name}`).toBe(doc);
      }
      // The toolbar reads the line as code: no heading level.
      expect(blocks(doc, [[at, at]]).states().heading, where).toBeNull();
    });
  }

  it('ordinary blank lines are still formatted where the result reads as asked', () => {
    const doc = 'alpha\n\n\nomega';
    const at = 7;
    for (const [name, command, result] of [
      ['Heading 2', (view) => setHeading(view, 2), 'alpha\n\n## \nomega'],
      ['Quote', (view) => toggleQuote(view), 'alpha\n\n> \nomega'],
      ['Bullet list', (view) => toggleList(view, 'bullet'), 'alpha\n\n- \nomega'],
      ['Numbered list', (view) => toggleList(view, 'ordered'), 'alpha\n\n1. \nomega'],
    ]) {
      const e = blocks(doc, [[at, at]]);
      expect(command(e.view), name).toBe(true);
      expect(e.text(), name).toBe(result);
      const caret = result.indexOf(' \nomega') + 1;
      expect(e.ranges(), name).toEqual([[caret, caret]]);
      expect(e.depth(), name).toBe(1);
      e.undo();
      expect(e.text(), name).toBe(doc);
      expect(e.ranges(), name).toEqual([[at, at]]);
    }
    // At the start of the document too.
    const first = blocks('\nnext', [[0, 0]]);
    setHeading(first.view, 1);
    expect(first.text()).toBe('# \nnext');
  });

  it('a blank-line edit that would change the text around it is checked, not exempt', () => {
    // Right under a paragraph, `-` would underline it as a Setext heading and
    // `1.` would continue it; an empty task box would take in the next line.
    const under = 'alpha\n\nomega';
    for (const kind of ['bullet', 'ordered', 'task']) {
      const e = blocks(under, [[6, 6]]);
      expectDeclined(e, () => toggleList(e.view, kind));
    }
    const above = blocks('alpha\n\n\nomega', [[7, 7]]);
    expectDeclined(above, () => toggleList(above.view, 'task'));
    // A heading there reads as asked.
    const heading = blocks(under, [[6, 6]]);
    setHeading(heading.view, 2);
    expect(heading.text()).toBe('alpha\n## \nomega');
  });

  it('selection boundaries: a selection ending where a protected line starts leaves it out', () => {
    const doc = 'alpha\n```\n\n```';
    // `alpha` and the line break after it: only `alpha` is covered.
    const e = blocks(doc, [[0, 6]]);
    setHeading(e.view, 2);
    expect(e.text()).toBe('## alpha\n```\n\n```');
    // From the protected blank line into the text after the fence: declined.
    const into = 'alpha\n```\nx\n\n```\nomega';
    const from = into.indexOf('\n\n') + 1;
    for (const [name, command] of COMMANDS) {
      const s = blocks(into, [[from, into.length]]);
      expectDeclined(s, () => command(s.view));
      expect(s.ranges(), name).toEqual([[from, into.length]]);
    }
  });

  it('several selections: one on a protected blank line declines them all, keeping every selection and the primary', () => {
    const doc = 'alpha\n\n\n```\nx\n\ny\n```';
    const ordinary = 7;
    const inCode = doc.indexOf('x\n') + 2;
    for (const [name, command] of COMMANDS) {
      const e = blocks(doc, [[ordinary, ordinary], [inCode, inCode]], 1);
      expectDeclined(e, () => command(e.view));
      expect(e.ranges(), name).toEqual([[ordinary, ordinary], [inCode, inCode]]);
      expect(e.main(), name).toBe(1);
    }
  });

  it('a whole code block can still be quoted when its code stays intact', () => {
    const doc = 'Intro\n\n```js\nconst a = 1;\nconst b = 2;\n```';
    const from = doc.indexOf('```');
    const e = blocks(doc, [[from, doc.length]]);
    expect(toggleQuote(e.view)).toBe(true);
    expect(e.text()).toBe('Intro\n\n> ```js\n> const a = 1;\n> const b = 2;\n> ```');
    expect(html(e.text())).toContain('<blockquote>');
    expect(html(e.text())).toContain('const a = 1;\nconst b = 2;\n</code></pre>');
    expect(e.depth()).toBe(1);
    // With an empty line inside, quoting only the written lines would split
    // the code: declined untouched.
    const gap = '```\nx\n\ny\n```';
    const g = blocks(gap, [[0, gap.length]]);
    expectDeclined(g, () => toggleQuote(g.view));
  });
});

// UX-WP02-B-F2: a block command changes only the structure it is asked for.
// The text keeps its meaning: no literal `###` taken as closing marks, no
// emphasis, code span or link broken across lines, no character made a mark.
describe('UX-WP02-B-F2: block commands keep the inline meaning of the text', () => {
  it('trailing literal hashes would become closing marks: the heading is declined', () => {
    const doc = 'Release notes ###';
    expect(html(doc)).toBe('<p>Release notes ###</p>\n');
    for (const level of [1, 2, 3, 4]) {
      const e = blocks(doc, [[2, 2]]);
      expectDeclined(e, () => setHeading(e.view, level));
      expect(e.ranges()).toEqual([[2, 2]]);
    }
    // Other block commands keep the hashes as text.
    const quote = blocks(doc, [[2, 2]]);
    toggleQuote(quote.view);
    expect(quote.text()).toBe('> Release notes ###');
    expect(html(quote.text())).toContain('<p>Release notes ###</p>');
  });

  it('existing closing marks and hashes that are content still work as before', () => {
    const closing = caretIn('## Release notes ###', 'notes');
    setHeading(closing.view, 3);
    expect(closing.text()).toBe('### Release notes ###');
    expect(html(closing.text())).toBe('<h3>Release notes</h3>\n');
    for (const [source, result] of [['Issue #5', '## Issue #5'], ['C#', '## C#'], ['#5 bolts', '## #5 bolts']]) {
      const e = blocks(source, [[1, 1]]);
      expect(setHeading(e.view, 2), source).toBe(true);
      expect(e.text(), source).toBe(result);
      expect(e.depth(), source).toBe(1);
    }
  });

  it('multi-line emphasis would be broken into literal asterisks: declined by every command that would break it', () => {
    const doc = '*first\nsecond*';
    expect(html(doc)).toBe('<p><em>first<br />\nsecond</em></p>\n');
    for (const [name, command] of [
      ['Heading 2', (view) => setHeading(view, 2)],
      ['Bullet list', (view) => toggleList(view, 'bullet')],
      ['Numbered list', (view) => toggleList(view, 'ordered')],
      ['Task list', (view) => toggleList(view, 'task')],
    ]) {
      const all = blocks(doc, [[0, doc.length]]);
      expectDeclined(all, () => command(all.view));
      expect(all.ranges(), name).toEqual([[0, doc.length]]);
      // From the first line alone too: the second line's `*` would be literal.
      const one = blocks(doc, [[1, 1]]);
      expectDeclined(one, () => command(one.view));
    }
    // Quoting both lines keeps the emphasis whole.
    const quote = blocks(doc, [[0, doc.length]]);
    toggleQuote(quote.view);
    expect(quote.text()).toBe('> *first\n> second*');
    expect(html(quote.text())).toBe('<blockquote>\n<p><em>first<br />\nsecond</em></p>\n</blockquote>\n');
  });

  it('other inline constructs across the lines: code spans, links, strikethrough and strong emphasis', () => {
    for (const doc of ['`code\nspan`', '[link\ntext](https://example.com)', '~~gone\nnow~~', '**bold\ntext**']) {
      const e = blocks(doc, [[0, doc.length]]);
      expectDeclined(e, () => setHeading(e.view, 2));
      const list = blocks(doc, [[0, doc.length]]);
      expectDeclined(list, () => toggleList(list.view, 'bullet'));
    }
  });

  it('inline formatting inside one line, and plain multi-line text, become headings as before', () => {
    const doc = 'Some *soft* and **bold** `code` text';
    const e = blocks(doc, [[2, 2]]);
    setHeading(e.view, 2);
    expect(e.text()).toBe(`## ${doc}`);
    expect(html(e.text())).toBe('<h2>Some <em>soft</em> and <strong>bold</strong> <code>code</code> text</h2>\n');
    const plain = blocks('one\ntwo', [[0, 7]]);
    setHeading(plain.view, 3);
    expect(plain.text()).toBe('### one\n### two');
    expect(plain.ranges()).toEqual([[4, 15]]);
    expect(plain.depth()).toBe(1);
    plain.undo();
    expect(plain.text()).toBe('one\ntwo');
    expect(plain.ranges()).toEqual([[0, 7]]);
    plain.redo();
    expect(plain.text()).toBe('### one\n### two');
  });
});

// UX-WP02-B-F3: a lazy continuation line keeps its source text while changing
// its block. A command's untouched lines must stay in the blocks the parse put
// them in; the toolbar reads a lazy line as in the list or quote it continues.
describe('UX-WP02-B-F3: block commands keep untouched lines in their blocks', () => {
  const doc = 'First line\nsecond line';
  const caret = 'First '.length;

  it('a new item or quote that would take in the next, unselected line is declined', () => {
    for (const [name, command] of [
      ['Bullet list', (view) => toggleList(view, 'bullet')],
      ['Numbered list', (view) => toggleList(view, 'ordered')],
      ['Task list', (view) => toggleList(view, 'task')],
      ['Quote', (view) => toggleQuote(view)],
    ]) {
      const e = blocks(doc, [[caret, caret]]);
      expectDeclined(e, () => command(e.view));
      expect(e.ranges(), name).toEqual([[caret, caret]]);
    }
    // A heading is one line: the next line stays a paragraph of its own.
    const heading = blocks(doc, [[caret, caret]]);
    setHeading(heading.view, 2);
    expect(heading.text()).toBe('## First line\nsecond line');
    expect(html(heading.text())).toBe('<h2>First line</h2>\n<p>second line</p>\n');
  });

  it('an unselected line before the edited one stays as it was', () => {
    const at = doc.indexOf('second') + 2;
    for (const [command, result] of [
      [(view) => toggleList(view, 'bullet'), 'First line\n- second line'],
      [(view) => toggleList(view, 'ordered'), 'First line\n1. second line'],
      [(view) => toggleList(view, 'task'), 'First line\n- [ ] second line'],
      [(view) => toggleQuote(view), 'First line\n> second line'],
    ]) {
      const e = blocks(doc, [[at, at]]);
      expect(command(e.view), result).toBe(true);
      expect(e.text()).toBe(result);
      expect(html(e.text()).startsWith('<p>First line</p>'), result).toBe(true);
    }
  });

  it('both lines selected, or separate paragraphs, are formatted as before', () => {
    const both = blocks(doc, [[0, doc.length]]);
    toggleList(both.view, 'bullet');
    expect(both.text()).toBe('- First line\n- second line');
    expect(both.ranges()).toEqual([[2, doc.length + 4]]);
    const apart = blocks('First\n\nSecond', [[2, 2]]);
    toggleList(apart.view, 'ordered');
    expect(apart.text()).toBe('1. First\n\nSecond');
    const quoteApart = blocks('First\n\nSecond', [[2, 2]]);
    toggleQuote(quoteApart.view);
    expect(quoteApart.text()).toBe('> First\n\nSecond');
  });

  it('removing an item or quote that an unselected line lazily continues is declined', () => {
    for (const [source, command] of [
      ['- a\nb', (view) => toggleList(view, 'bullet')],
      ['1. a\nb', (view) => toggleList(view, 'ordered')],
      ['- [x] a\nb', (view) => toggleList(view, 'task')],
      ['- a\nb', (view) => toggleList(view, 'ordered')],
      ['> a\nb', (view) => toggleQuote(view)],
    ]) {
      const at = source.indexOf('a') + 1;
      const e = blocks(source, [[at, at]]);
      expectDeclined(e, () => command(e.view));
      expect(e.ranges(), source).toEqual([[at, at]]);
    }
  });

  it('a lazy continuation line reads as in the list or quote it continues: mixed, never inactive', () => {
    for (const [source, format] of [
      ['- First line\nsecond line', 'bullet'],
      ['1. First line\nsecond line', 'ordered'],
      ['- [ ] First line\nsecond line', 'task'],
      ['> First line\nsecond line', 'quote'],
    ]) {
      expect(caretIn(source, 'second', 2).states()[format], source).toBe('mixed');
      expect(caretIn(source, 'First', 2).states()[format], source).toBe('active');
    }
    // An indented continuation line carries the item itself.
    expect(caretIn('- First\n  more', 'more').states().bullet).toBe('active');
    expect(caretIn('Plain\ntext', 'text').states())
      .toMatchObject({ quote: 'inactive', bullet: 'inactive', ordered: 'inactive', task: 'inactive' });
  });

  it('existing conversions and task states are kept', () => {
    const list = blocks('- a\n- b', [[0, 7]]);
    toggleList(list.view, 'ordered');
    expect(list.text()).toBe('1. a\n2. b');
    const tasks = '- [x] done\n- [X] shipped\nnext';
    const t = blocks(tasks, [[0, tasks.length]]);
    toggleList(t.view, 'task');
    expect(t.text()).toBe('- [x] done\n- [X] shipped\n- [ ] next');
    expect(t.depth()).toBe(1);
  });
});

// UX-WP02-B-F4: Heading 5 and 6 are read like the others; the menu (which
// offers 1–4) shows them as read-only context.
describe('UX-WP02-B-F4: Heading 5 and 6 are read as their level', () => {
  it('reads levels 1–6, Paragraph, and mixed levels', () => {
    for (const level of [1, 2, 3, 4, 5, 6]) {
      expect(caretIn(`${'#'.repeat(level)} Title`, 'Title', 2).states(), String(level))
        .toMatchObject({ heading: level, headingMixed: false, headingLevels: [level] });
    }
    expect(caretIn('Title', 'Title', 2).states()).toMatchObject({ heading: 0, headingMixed: false });
    const doc = '##### Five\n## Two\n###### Six';
    expect(blocks(doc, [[0, doc.length]]).states()).toMatchObject({ heading: null, headingMixed: true, headingLevels: [2, 5, 6] });
  });
});

// UX-WP02-B-F2 (review R2): the whole selection is checked before any blank
// line is set aside; meaningful whitespace (hard breaks, code indentation) is
// part of the text's meaning; untouched lines keep their containers' relations.
const BLOCK_COMMANDS = [
  ['Heading 2', (view) => setHeading(view, 2)],
  ['Quote', (view) => toggleQuote(view)],
  ['Bullet list', (view) => toggleList(view, 'bullet')],
  ['Numbered list', (view) => toggleList(view, 'ordered')],
  ['Task list', (view) => toggleList(view, 'task')],
];

describe('UX-WP02-B-F2 A: a protected blank line in any selection declines the command', () => {
  const expectAllDeclined = (doc, ranges, main) => {
    for (const [name, command] of BLOCK_COMMANDS) {
      const e = blocks(doc, ranges, main);
      expectDeclined(e, () => command(e.view));
      expect(e.text(), name).toBe(doc);
      expect(e.ranges(), name).toEqual(ranges);
      expect(e.main(), name).toBe(main);
    }
  };

  it('the reported source: a caret in Intro and a primary caret on the fenced blank line', () => {
    const doc = 'Intro\n\n```text\nalpha\n\nomega\n```';
    expect(doc.slice(20, 22)).toBe('\n\n');
    expectAllDeclined(doc, [[2, 2], [21, 21]], 1);
    // The protected caret as a secondary selection too.
    expectAllDeclined(doc, [[2, 2], [21, 21]], 0);
    // A backwards selection in Intro with the protected caret.
    expectAllDeclined(doc, [[4, 1], [21, 21]], 0);
  });

  it('indented code and HTML blocks: a blank line of theirs in another selection', () => {
    const code = 'Intro\n\n    a\n\n    b';
    const codeBlank = code.indexOf('a\n') + 2;
    expect(code[codeBlank]).toBe('\n');
    expectAllDeclined(code, [[2, 2], [codeBlank, codeBlank]], 1);
    const htmlBlock = 'Intro\n\n<pre>\na\n\nb\n</pre>';
    const blank = htmlBlock.indexOf('a\n') + 2;
    expectAllDeclined(htmlBlock, [[2, 2], [blank, blank]], 0);
    // One selection from Intro into the HTML block's blank line.
    expectAllDeclined(htmlBlock, [[0, blank]], 0);
  });

  it('ordinary blank lines in another selection are still set aside as before', () => {
    const doc = 'Intro\n\n\nomega';
    const e = blocks(doc, [[2, 2], [7, 7]], 1);
    expect(setHeading(e.view, 2)).toBe(true);
    expect(e.text()).toBe('## Intro\n\n\nomega');
    expect(e.ranges()).toEqual([[5, 5], [10, 10]]);
    expect(e.main()).toBe(1);
    expect(e.depth()).toBe(1);
    e.undo();
    expect(e.text()).toBe(doc);
    expect(e.ranges()).toEqual([[2, 2], [7, 7]]);
    expect(e.main()).toBe(1);
    e.redo();
    expect(e.text()).toBe('## Intro\n\n\nomega');
  });

  it('a selection ending where the protected blank line starts leaves it out', () => {
    // `Intro` and its line break, next to a fence whose only line is blank.
    const doc = 'Intro\n```\n\n```';
    const e = blocks(doc, [[0, 6]]);
    expect(setHeading(e.view, 2)).toBe(true);
    expect(e.text()).toBe('## Intro\n```\n\n```');
    // Two selections, one ending at the blank line's start: the code line it
    // covers declines the heading, as code always has.
    const code = 'Intro\n```\nx\n\ny\n```';
    const blank = code.indexOf('x\n') + 2;
    const s = blocks(code, [[0, 2], [blank - 2, blank]]);
    expectDeclined(s, () => setHeading(s.view, 2));
  });

  it('a whole code block can still be quoted', () => {
    const doc = 'Intro\n\n```js\nconst a = 1;\n```';
    const e = blocks(doc, [[doc.indexOf('```'), doc.length]]);
    expect(toggleQuote(e.view)).toBe(true);
    expect(e.text()).toBe('Intro\n\n> ```js\n> const a = 1;\n> ```');
    expect(e.depth()).toBe(1);
  });
});

describe('UX-WP02-B-F2 B: hard breaks and code whitespace keep their meaning', () => {
  it('the reported two-space hard break would be lost: declined', () => {
    const doc = 'alpha  \nomega';
    expect(html(doc)).toBe('<p>alpha<br />\nomega</p>\n');
    for (const [name, command] of BLOCK_COMMANDS.filter(([name]) => name !== 'Quote')) {
      const e = blocks(doc, [[2, 2]]);
      expectDeclined(e, () => command(e.view));
      expect(e.ranges(), name).toEqual([[2, 2]]);
      const all = blocks(doc, [[0, doc.length]]);
      expectDeclined(all, () => command(all.view));
    }
    // Quoting the whole paragraph keeps the break.
    const quote = blocks(doc, [[0, doc.length]]);
    expect(toggleQuote(quote.view)).toBe(true);
    expect(quote.text()).toBe('> alpha  \n> omega');
    expect(html(quote.text())).toBe('<blockquote>\n<p>alpha<br />\nomega</p>\n</blockquote>\n');
    quote.undo();
    expect(quote.text()).toBe(doc);
    const back = blocks('> alpha  \n> omega', [[0, 17]]);
    expect(toggleQuote(back.view)).toBe(true);
    expect(back.text()).toBe(doc);
  });

  it('a backslash hard break is kept or the command declined', () => {
    const doc = 'alpha\\\nomega';
    expect(html(doc)).toBe('<p>alpha<br />\nomega</p>\n');
    const e = blocks(doc, [[2, 2]]);
    expectDeclined(e, () => setHeading(e.view, 2));
    const list = blocks(doc, [[0, doc.length]]);
    expectDeclined(list, () => toggleList(list.view, 'bullet'));
    const quote = blocks(doc, [[0, doc.length]]);
    expect(toggleQuote(quote.view)).toBe(true);
    expect(html(quote.text())).toBe('<blockquote>\n<p>alpha<br />\nomega</p>\n</blockquote>\n');
  });

  it('the reported quoted fence: taking the quote off would re-indent its code', () => {
    const doc = '>  ```\n>one\n>\ttwo\n>  ```';
    expect(html(doc)).toContain('<pre><code>one\n two\n</code></pre>');
    expect(html(' ```\none\n\ttwo\n ```')).toContain('<pre><code>one\n   two\n</code></pre>');
    const e = blocks(doc, [[0, doc.length]]);
    expectDeclined(e, () => toggleQuote(e.view));
    expect(e.ranges()).toEqual([[0, doc.length]]);
  });

  it('a quoted tab-indented code span line would become different code: declined', () => {
    const doc = '>\t\t`code`\n> more';
    expect(html(doc)).toContain('<pre><code>  `code`\n</code></pre>');
    // Without the quote, its tabs would leave a tab in the code instead.
    expect(html('\t\t`code`\nmore')).toContain('<pre><code>\t`code`\n</code></pre>');
    const e = blocks(doc, [[0, doc.length]]);
    expectDeclined(e, () => toggleQuote(e.view));
    // One tab: a quoted code span, never turned into a code block.
    const inline = '>\t`code`';
    expect(html(inline)).toBe('<blockquote>\n<p><code>code</code></p>\n</blockquote>\n');
    const one = blocks(inline, [[3, 3]]);
    expectDeclined(one, () => toggleQuote(one.view));
  });

  it('code whose text is kept is quoted and unquoted as before', () => {
    const doc = '```js\nconst a\n\tb\n  c\n```';
    const e = blocks(doc, [[0, doc.length]]);
    expect(toggleQuote(e.view)).toBe(true);
    expect(e.text()).toBe('> ```js\n> const a\n> \tb\n>   c\n> ```');
    expect(html(e.text())).toContain('<pre><code class="language-js">const a\n\tb\n  c\n</code></pre>');
    const back = blocks(e.text(), [[0, e.text().length]]);
    expect(toggleQuote(back.view)).toBe(true);
    expect(back.text()).toBe(doc);
    // A heading beside unchanged indented code.
    const beside = blocks('Intro\n\n    code\n\tmore', [[2, 2]]);
    expect(setHeading(beside.view, 2)).toBe(true);
    expect(beside.text()).toBe('## Intro\n\n    code\n\tmore');
  });
});

describe('UX-WP02-B-F2 C: untouched lines keep their quotes, lists and items', () => {
  it('the reported quotations would merge, and the merged one split: both declined', () => {
    const doc = '> first\n## Bridge\n> last';
    const e = blocks(doc, [[13, 13]]);
    expectDeclined(e, () => toggleQuote(e.view));
    expect(e.ranges()).toEqual([[13, 13]]);
    const joined = '> first\n> ## Bridge\n> last';
    const split = blocks(joined, [[15, 15]]);
    expectDeclined(split, () => toggleQuote(split.view));
    expect(split.ranges()).toEqual([[15, 15]]);
    // A quoted blank line would join two quotations.
    const apart = blocks('> a\n\n> b', [[4, 4]]);
    expectDeclined(apart, () => toggleQuote(apart.view));
  });

  it('the reported lists would merge, and a list split: declined', () => {
    const doc = '- first\n\nintro\n\n- last';
    const at = doc.indexOf('intro') + 2;
    for (const kind of ['bullet', 'task']) {
      const e = blocks(doc, [[at, at]]);
      expectDeclined(e, () => toggleList(e.view, kind));
      expect(e.ranges()).toEqual([[at, at]]);
    }
    // A numbered item between two bulleted lists joins neither.
    const ordered = blocks(doc, [[at, at]]);
    expect(toggleList(ordered.view, 'ordered')).toBe(true);
    expect(ordered.text()).toBe('- first\n\n1. intro\n\n- last');
    const three = '- first\n\n- mid\n\n- last';
    const mid = three.indexOf('mid') + 1;
    for (const kind of ['bullet', 'ordered']) {
      const e = blocks(three, [[mid, mid]]);
      expectDeclined(e, () => toggleList(e.view, kind));
    }
    // A middle item made numbered, or a heading, would divide its list.
    const tight = blocks('- a\n- b\n- c', [[6, 6]]);
    expectDeclined(tight, () => toggleList(tight.view, 'ordered'));
    const loose = blocks('- a\n\n- b', [[4, 4]]);
    expectDeclined(loose, () => setHeading(loose.view, 2));
  });

  it('lazy continuations are still declined, and ordinary changes still apply', () => {
    const lazy = blocks('- a\nb', [[2, 2]]);
    expectDeclined(lazy, () => toggleList(lazy.view, 'bullet'));
    for (const [source, ranges, command, result] of [
      ['- a\n- b\nc', [[8, 8]], (view) => toggleList(view, 'bullet'), '- a\n- b\n- c'],
      ['- a\n- b\n- c', [[6, 6]], (view) => toggleList(view, 'task'), '- a\n- [ ] b\n- c'],
      ['- a\n- b', [[0, 7]], (view) => toggleList(view, 'ordered'), '1. a\n2. b'],
      ['- [x] a\n- [ ] b', [[0, 15]], (view) => toggleList(view, 'task'), 'a\nb'],
      ['> a\n>\n> b', [[2, 2]], (view) => toggleQuote(view), 'a\n>\n> b'],
      ['> a\n> b', [[0, 7]], (view) => toggleQuote(view), 'a\nb'],
      ['First\n\nSecond', [[2, 2]], (view) => toggleQuote(view), '> First\n\nSecond'],
      ['- a\n\n  more\n\nnext', [[16, 16]], (view) => setHeading(view, 2), '- a\n\n  more\n\n## next'],
    ]) {
      const e = blocks(source, ranges);
      expect(command(e.view), source).toBe(true);
      expect(e.text(), source).toBe(result);
      expect(e.depth(), source).toBe(1);
      e.undo();
      expect(e.text(), source).toBe(source);
      expect(e.ranges(), source).toEqual(ranges);
    }
  });
});

// UX-WP02-C: Link inside an existing inline link selects its destination
// (read from Markdown's parse) without changing the source; elsewhere it makes
// a link as before. The Code block menu reads each selected block's language
// and changes only that, once per block, in one Undo step.
const selectedTexts = (e) => e.view.state.selection.ranges.map((range) => e.view.state.sliceDoc(range.from, range.to));
// Link selected `destinations`, one per selection, changing nothing.
function expectDestinations(e, destinations) {
  const before = e.text();
  expect(insertLink(e.view)).toBe(true);
  expect(e.text()).toBe(before);
  expect(e.depth()).toBe(0);
  expect(e.dispatched).toHaveLength(1);
  expect(e.dispatched[0].changes).toBeUndefined();
  expect(selectedTexts(e)).toEqual(destinations);
}
function expectLinkDeclined(e) {
  const before = e.view.state;
  expect(insertLink(e.view)).toBe(false);
  expect(e.view.state).toBe(before);
  expect(e.dispatched).toHaveLength(0);
  expect(e.depth()).toBe(0);
}

describe('UX-WP02-C A: an existing link’s destination is selected from the parse', () => {
  const doc = 'See [Project documentation](https://example.com) here.';

  it('a caret in the label or the destination selects the destination', () => {
    for (const [needle, offset] of [['Project', 0], ['Project', 3], ['documentation', 13], ['example', 2], ['https', 0], ['.com', 4]]) {
      const e = caretIn(doc, needle, offset);
      expectDestinations(e, ['https://example.com']);
      expect(e.ranges(), `${needle}+${offset}`).toEqual([[pos(doc, 'https'), pos(doc, '.com', 4)]]);
    }
  });

  it('a caret just outside the link is not in it: Link makes a new link there', () => {
    for (const at of [pos(doc, '['), pos(doc, ') here') + 1]) {
      const e = blocks(doc, [[at, at]]);
      expect(insertLink(e.view)).toBe(true);
      expect(e.text()).toContain('[link text](https://)');
      expect(e.text()).toContain('[Project documentation](https://example.com)');
      expect(e.depth()).toBe(1);
    }
  });

  it('a partial label, a partial destination, label to destination, and the whole link', () => {
    for (const [anchor, head] of [
      [pos(doc, 'Project'), pos(doc, 'Project', 7)],
      [pos(doc, 'ject docu'), pos(doc, 'ject docu', 9)],
      [pos(doc, 'example'), pos(doc, 'example', 7)],
      [pos(doc, 'documentation'), pos(doc, 'example')],
      [pos(doc, '['), pos(doc, ') here') + 1],
      // Backwards too.
      [pos(doc, 'example', 7), pos(doc, 'Project')],
    ]) {
      expectDestinations(blocks(doc, [[anchor, head]]), ['https://example.com']);
    }
  });

  it('selects only the destination: titles, angle brackets, parentheses, escapes, relative and empty', () => {
    for (const [source, needle, destination] of [
      ['[Docs](https://example.com "The title")', 'Docs', 'https://example.com'],
      ['[Docs](https://example.com \'t\')', 'Docs', 'https://example.com'],
      ['[Docs](https://example.com (t))', 'Docs', 'https://example.com'],
      ['[Docs](https://example.com "Title")', 'Title', 'https://example.com'],
      ['[Docs](<docs/my file.md> "t")', 'Docs', 'docs/my file.md'],
      ['[Docs](<>)', 'Docs', ''],
      ['[Docs](https://en.wikipedia.org/wiki/Foo_(bar))', 'Docs', 'https://en.wikipedia.org/wiki/Foo_(bar)'],
      ['[Docs](a\\)b)', 'Docs', 'a\\)b'],
      ['[Docs](../notes/plan.md#next)', 'Docs', '../notes/plan.md#next'],
      ['[Docs](  spaced  )', 'Docs', 'spaced'],
      ['[Docs]()', 'Docs', ''],
      ['[**Bold** and `code` label](https://example.com)', 'old', 'https://example.com'],
      ['[*a* ~~b~~](x.md)', 'b~', 'x.md'],
      ['[![logo](logo.png)](https://example.com)', '](https', 'https://example.com'],
      ['> - [Quoted](https://example.com/q)', 'uoted', 'https://example.com/q'],
      ['# A [heading](#top) link', 'head', '#top'],
      ['| [cell](c.md) | b |\n| - | - |', 'cell', 'c.md'],
    ]) {
      expectDestinations(caretIn(source, needle, 1), [destination]);
    }
    // An empty destination is the place between the parentheses.
    const empty = caretIn('[Docs]()', 'Docs', 1);
    insertLink(empty.view);
    expect(empty.ranges()).toEqual([[7, 7]]);
    const angle = caretIn('[Docs](<>)', 'Docs', 1);
    insertLink(angle.view);
    expect(angle.ranges()).toEqual([[8, 8]]);
  });

  it('typing over the selected destination replaces only it, as its own Undo step', () => {
    const e = caretIn(doc, 'Project', 2);
    insertLink(e.view);
    const { from, to } = e.view.state.selection.main;
    e.view.dispatch({ changes: { from, to, insert: 'https://example.org/new' }, userEvent: 'input.type' });
    expect(e.text()).toBe('See [Project documentation](https://example.org/new) here.');
    expect(e.depth()).toBe(1);
    e.undo();
    expect(e.text()).toBe(doc);
    expect(e.depth()).toBe(0);
  });

  it('declines in images, autolinks and reference links, never nesting a link', () => {
    for (const [source, needle, offset] of [
      ['An ![image alt](pic.png) here', 'alt', 1],
      ['An ![image alt](pic.png) here', 'pic', 1],
      ['[![logo](logo.png)](https://example.com)', 'logo]', 1],
      ['![a [b](c) d](e)', 'b]', 0],
      ['Visit <https://example.com> now', 'example', 1],
      ['See [Docs][ref] now\n\n[ref]: https://example.com', 'Docs', 1],
      ['See [Docs][] now\n\n[Docs]: https://example.com', 'Docs', 1],
      ['See [Docs] now\n\n[Docs]: https://example.com', 'Docs', 1],
    ]) {
      expectLinkDeclined(caretIn(source, needle, offset));
    }
  });

  it('declines a selection that holds or reaches into a link', () => {
    for (const [from, to] of [
      [0, pos(doc, 'Project')],
      [0, doc.length],
      [pos(doc, 'here'), pos(doc, 'example')],
      [pos(doc, ' ['), pos(doc, ') here') + 1],
    ]) {
      expectLinkDeclined(blocks(doc, [[from, to]]));
    }
    // Part of an image: declined; a whole image may still become link text.
    const image = 'An ![alt](pic.png) here';
    expectLinkDeclined(blocks(image, [[pos(image, 'An'), pos(image, 'alt')]]));
    const whole = blocks(image, [[pos(image, '!'), pos(image, ') here') + 1]]);
    expect(insertLink(whole.view)).toBe(true);
    expect(whole.text()).toBe('An [![alt](pic.png)](https://) here');
    expect(selectedTexts(whole)).toEqual(['https://']);
  });

  it('literal and escaped link-like text is not an existing link', () => {
    // Escaped: not a link, so Link makes one as before.
    const escaped = caretIn('\\[a](b) x', 'x', 1);
    expect(insertLink(escaped.view)).toBe(true);
    expect(escaped.text()).toBe('\\[a](b) x[link text](https://)');
    // Code text never yields a destination selection: Link inserts as it did.
    for (const source of ['Run `[a](b)` now', '```\n[a](b)\n```']) {
      const e = caretIn(source, 'a]', 1);
      expect(insertLink(e.view), source).toBe(true);
      expect(e.text(), source).toBe(source.replace('[a]', '[a[link text](https://)]'));
    }
  });

  it('keeps ordinary link creation: selected text, a selected URL, a caret, and bare URL text', () => {
    const label = blocks('see site', [[4, 8]]);
    insertLink(label.view);
    expect(label.text()).toBe('see [site](https://)');
    expect(selectedTexts(label)).toEqual(['https://']);
    expect(label.depth()).toBe(1);
    const url = blocks('https://example.com', [[0, 19]]);
    insertLink(url.view);
    expect(url.text()).toBe('[link text](https://example.com)');
    expect(selectedTexts(url)).toEqual(['link text']);
    const caret = blocks('a ', [[2, 2]]);
    insertLink(caret.view);
    expect(caret.text()).toBe('a [link text](https://)');
    expect(selectedTexts(caret)).toEqual(['link text']);
    // Bare URL text is ordinary text, not an existing link.
    const bare = 'go https://example.com now';
    const inUrl = blocks(bare, [[pos(bare, 'https'), pos(bare, '.com', 4)]]);
    insertLink(inUrl.view);
    expect(inUrl.text()).toBe('go [link text](https://example.com) now');
    // Several plain selections each become a link, in one Undo step.
    const two = blocks('one two', [[0, 3], [4, 7]], 1);
    insertLink(two.view);
    expect(two.text()).toBe('[one](https://) [two](https://)');
    expect(selectedTexts(two)).toEqual(['https://', 'https://']);
    expect(two.main()).toBe(1);
    expect(two.depth()).toBe(1);
  });
});

describe('UX-WP02-C B: link destination selections', () => {
  const doc = '[One](https://one.example) and [Two](https://two.example)';

  it('each selection in its own link selects its destination, keeping the primary', () => {
    const e = blocks(doc, [[pos(doc, 'One', 1), pos(doc, 'One', 1)], [pos(doc, 'Two', 1), pos(doc, 'two.ex')]], 1);
    expectDestinations(e, ['https://one.example', 'https://two.example']);
    expect(e.main()).toBe(1);
    const first = blocks(doc, [[pos(doc, 'One', 1), pos(doc, 'One', 1)], [pos(doc, 'Two', 1), pos(doc, 'Two', 1)]], 0);
    insertLink(first.view);
    expect(first.main()).toBe(0);
  });

  it('two selections in one link would become one: declined', () => {
    expectLinkDeclined(blocks(doc, [[1, 1], [pos(doc, 'one.ex'), pos(doc, 'one.ex')]]));
    expectLinkDeclined(blocks(doc, [[1, 2], [3, 4]]));
  });

  it('an existing link with ordinary text, or with a link it cannot edit, is declined', () => {
    const mixed = `${doc} plain`;
    expectLinkDeclined(blocks(mixed, [[1, 1], [mixed.length - 2, mixed.length - 2]]));
    expectLinkDeclined(blocks(mixed, [[1, 1], [mixed.length - 5, mixed.length]], 1));
    const reference = '[One](https://one.example) [Two][r]\n\n[r]: x';
    expectLinkDeclined(blocks(reference, [[1, 1], [pos(reference, 'Two', 1), pos(reference, 'Two', 1)]]));
  });

  it('the destination selection is no Undo step, and typing before it stays its own', () => {
    const e = blocks(doc, [[0, 0]]);
    e.view.dispatch({ changes: { from: 0, insert: 'x ' }, selection: EditorSelection.cursor(3), userEvent: 'input.type' });
    insertLink(e.view);
    expect(e.depth()).toBe(1);
    expect(selectedTexts(e)).toEqual(['https://one.example']);
    e.undo();
    expect(e.text()).toBe(doc);
  });
});

const codeState = (e) => codeLanguageStates(e.view.state);
// The whole document parsed, as the editor's background parse publishes it.
const parsed = (e) => {
  ensureSyntaxTree(e.view.state, e.view.state.doc.length, 5000);
  return e;
};

describe('UX-WP02-C C: an existing code block’s language', () => {
  it('reads the current language as the highlighter and help do', () => {
    for (const [info, current, others = []] of [
      ['python', 'python'],
      ['py', 'python'],
      ['javascript', 'js'],
      ['yml', 'yaml'],
      ['sh', 'bash'],
      ['python3', 'python'],
      ['', ''],
      ['text', ''],
      ['rust', null, ['rust']],
      ['zz-unknown title="x"', null, ['zz-unknown']],
      [' title="python"', ''],
      ['{.python}', ''],
      ['python title="x"', 'python'],
    ]) {
      const source = `Intro\n\n\`\`\`${info}\nbody\n\`\`\``;
      const state = codeState(parsed(caretIn(source, 'body', 2)));
      expect(state.read, info).toBe(true);
      expect(state.blocks, info).toBe(1);
      expect(state.current, info).toBe(current);
      expect(state.others, info).toEqual(others);
      expect(state.mixed, info).toBe(false);
    }
    // Outside every block: nothing is current.
    expect(codeState(parsed(caretIn('Intro\n\n```js\nx\n```', 'Intro', 1))))
      .toMatchObject({ read: true, blocks: 0, current: null, mixed: false });
    // On the opening fence and just after the closing one, as the menu always read it.
    expect(codeState(parsed(blocks('```js\nx\n```', [[0, 0]]))).current).toBe('js');
    expect(codeState(parsed(blocks('```js\nx\n```', [[11, 11]]))).current).toBe('js');
  });

  it('blocks that disagree, or a block and text, are mixed', () => {
    const doc = '```js\na\n```\n\n```python\nb\n```\n\n```rust\nc\n```\n\ntext';
    const at = (needle) => [pos(doc, needle, 1), pos(doc, needle, 1)];
    expect(codeState(parsed(blocks(doc, [at('\na'), at('\nb')]))))
      .toMatchObject({ blocks: 2, current: null, mixed: true, options: ['js', 'python'] });
    expect(codeState(parsed(blocks(doc, [at('\na'), at('\nc')]))))
      .toMatchObject({ current: null, mixed: true, options: ['js'], others: ['rust'] });
    const same = '```js\na\n```\n\n```javascript\nb\n```';
    expect(codeState(parsed(blocks(same, [[6, 6], [pos(same, '\nb', 1), pos(same, '\nb', 1)]]))))
      .toMatchObject({ blocks: 2, current: 'js', mixed: false });
    expect(codeState(parsed(blocks(doc, [at('\na'), [doc.length, doc.length]]))))
      .toMatchObject({ blocks: 1, current: null, mixed: true, partial: true, options: ['js'] });
  });

  it('changes only the language, keeping body, fence, prefixes and metadata', () => {
    for (const [source, needle, language, result] of [
      ['```python\nprint("Hello")\n```', 'print', 'js', '```js\nprint("Hello")\n```'],
      ['~~~~py\n  indented\t\n\n~~~~', 'indented', 'bash', '~~~~bash\n  indented\t\n\n~~~~'],
      ['> ```python title="x"\n> print("Hello")\n> ```', 'print', 'ts', '> ```ts title="x"\n> print("Hello")\n> ```'],
      ['- item\n\n  ````rust\n  fn main() {}\n  ````', 'fn', 'yaml', '- item\n\n  ````yaml\n  fn main() {}\n  ````'],
      ['```\nplain\n```', 'plain', 'css', '```css\nplain\n```'],
      ['``` {.x}\nplain\n```', 'plain', 'css', '``` css {.x}\nplain\n```'],
    ]) {
      const e = parsed(caretIn(source, needle, 1));
      expect(setCodeBlockLanguage(e.view, language), source).toBe(true);
      expect(e.text(), source).toBe(result);
      expect(e.depth(), source).toBe(1);
      e.undo();
      expect(e.text(), source).toBe(source);
    }
  });

  it('Plain text removes only the language; with metadata, text keeps it metadata', () => {
    for (const [source, result] of [
      ['```js\nx\n```', '```\nx\n```'],
      ['```rust\nx\n```', '```\nx\n```'],
      ['```js title="x"\nx\n```', '```text title="x"\nx\n```'],
      ['> ~~~py\n> x\n> ~~~', '> ~~~\n> x\n> ~~~'],
    ]) {
      const e = parsed(caretIn(source, 'x\n'));
      setCodeBlockLanguage(e.view, '');
      expect(e.text(), source).toBe(result);
      expect(e.depth(), source).toBe(1);
      expect(codeState(parsed(e)).current, source).toBe('');
    }
  });

  it('choosing the language a block already is changes nothing and adds no Undo step', () => {
    for (const [source, language] of [
      ['```python\nx\n```', 'python'],
      ['```py\nx\n```', 'python'],
      ['```javascript\nx\n```', 'js'],
      ['```python3 title="a"\nx\n```', 'python'],
      ['```\nx\n```', ''],
      ['```text\nx\n```', ''],
      ['``` title="x"\nx\n```', ''],
    ]) {
      const e = parsed(caretIn(source, '\nx', 1));
      const before = e.view.state;
      expect(setCodeBlockLanguage(e.view, language), source).toBe(true);
      expect(e.view.state, source).toBe(before);
      expect(e.dispatched, source).toHaveLength(0);
      expect(e.depth(), source).toBe(0);
    }
  });

  it('outside a block, a new block is still made as before', () => {
    const e = parsed(blocks('const a = 1;\nconst b = 2;', [[0, 25]]));
    setCodeBlockLanguage(e.view, 'js');
    expect(e.text()).toBe('```js\nconst a = 1;\nconst b = 2;\n```');
    const ticks = parsed(blocks('a ```` b', [[0, 8]]));
    setCodeBlockLanguage(ticks.view, '');
    expect(ticks.text()).toBe('`````\na ```` b\n`````');
  });
});

describe('UX-WP02-C D: code language transactions', () => {
  const doc = 'Lead\n\n```python\nfirst = 1\nsecond = 2\n```\n\n```js\nthird\n```';

  it('keeps carets and forward and backward selections on their text', () => {
    const from = pos(doc, 'first');
    const to = pos(doc, 'second', 6);
    for (const ranges of [[[from, to]], [[to, from]], [[from + 2, from + 2]]]) {
      const e = parsed(blocks(doc, ranges));
      const texts = selectedTexts(e);
      setCodeBlockLanguage(e.view, 'ts');
      expect(e.text()).toBe(doc.replace('```python', '```ts'));
      expect(selectedTexts(e)).toEqual(texts);
      const [anchor, head] = e.ranges()[0];
      expect(anchor > head).toBe(ranges[0][0] > ranges[0][1]);
      e.undo();
      expect(e.text()).toBe(doc);
      expect(e.ranges()).toEqual(ranges);
      e.redo();
      expect(e.text()).toBe(doc.replace('```python', '```ts'));
    }
  });

  it('several selections in one block change it once, keeping every selection and the primary', () => {
    const ranges = [[pos(doc, 'first'), pos(doc, 'first', 5)], [pos(doc, 'second', 3), pos(doc, 'second', 3)]];
    const e = parsed(blocks(doc, ranges, 1));
    setCodeBlockLanguage(e.view, 'yaml');
    expect(e.text()).toBe(doc.replace('```python', '```yaml'));
    expect(selectedTexts(e)).toEqual(['first', '']);
    expect(e.main()).toBe(1);
    expect(e.depth()).toBe(1);
    expect(e.dispatched).toHaveLength(1);
  });

  it('independent blocks change together, as one Undo step', () => {
    const ranges = [[pos(doc, 'first'), pos(doc, 'first')], [pos(doc, 'third', 2), pos(doc, 'third', 2)]];
    const e = parsed(blocks(doc, ranges, 1));
    setCodeBlockLanguage(e.view, 'bash');
    expect(e.text()).toBe(doc.replace('```python', '```bash').replace('```js', '```bash'));
    expect(e.depth()).toBe(1);
    expect(e.main()).toBe(1);
    expect(codeState(parsed(e))).toMatchObject({ current: 'bash', mixed: false });
    e.undo();
    expect(e.text()).toBe(doc);
    expect(codeState(parsed(e))).toMatchObject({ current: null, mixed: true, options: ['python', 'js'] });
    e.redo();
    expect(codeState(parsed(e)).current).toBe('bash');
    // A block already so is left alone; only the other changes.
    const one = parsed(blocks(doc, ranges));
    setCodeBlockLanguage(one.view, 'js');
    expect(one.text()).toBe(doc.replace('```python', '```js'));
  });

  it('a block and text, or a selection only partly in a block, is declined', () => {
    for (const ranges of [
      [[pos(doc, 'first'), pos(doc, 'first')], [1, 1]],
      [[1, pos(doc, 'first')]],
      [[pos(doc, 'second'), pos(doc, 'third')]],
    ]) {
      const e = parsed(blocks(doc, ranges));
      expectDeclined(e, () => setCodeBlockLanguage(e.view, 'css'));
    }
  });

  it('carets on the info string are mapped and kept apart', () => {
    const source = '```python\nx\n```';
    const e = parsed(blocks(source, [[3, 3], [9, 9], [11, 11]], 2));
    setCodeBlockLanguage(e.view, 'js');
    expect(e.text()).toBe('```js\nx\n```');
    expect(e.ranges()).toEqual([[3, 3], [5, 5], [7, 7]]);
    expect(e.main()).toBe(2);
  });
});

// UX-WP02-C-F1: the Code block menu reads every selection whole; a new code
// block is made for one selection only; bracketed text no definition matches
// is text to Link.
// A declined command keeps the very same state: source, every selection, its
// direction and the primary one; nothing dispatched, no Undo step.
function expectKept(e, run) {
  const ranges = e.ranges();
  const main = e.main();
  expectDeclined(e, run);
  expect(e.ranges()).toEqual(ranges);
  expect(e.main()).toBe(main);
}

describe('UX-WP02-C-F1 F2: a selection reaching around or into a fence', () => {
  const doc = 'Ordinary text before.\n\n```python\nprint("Hello")\n```\n\nOrdinary text after.';
  const fenceFrom = pos(doc, '```python');
  const fenceTo = pos(doc, '```\n\nOrdinary', 3);

  it('the reported whole-source selection, forward and backward, is declined and read as mixed', () => {
    for (const range of [[0, doc.length], [doc.length, 0]]) {
      const e = parsed(blocks(doc, [range]));
      expect(codeState(e)).toMatchObject({ read: true, blocks: 1, current: null, mixed: true, partial: true, options: ['python'] });
      expectKept(e, () => setCodeBlockLanguage(e.view, 'js'));
    }
  });

  it('a whole fence with text before it, after it, or several fences with text between: declined', () => {
    const many = 'a\n\n```js\nx\n```\n\nmiddle\n\n~~~python\ny\n~~~\n\nz';
    for (const [source, ranges] of [
      [doc, [[0, fenceTo]]],
      [doc, [[fenceTo, 0]]],
      [doc, [[fenceFrom, doc.length]]],
      [doc, [[doc.length, fenceFrom]]],
      [doc, [[fenceFrom - 1, fenceTo + 1]]],
      [many, [[0, many.length]]],
      [many, [[pos(many, '```js'), pos(many, '~~~\n', 3)]]],
      [many, [[pos(many, 'middle'), many.length]]],
    ]) {
      const e = parsed(blocks(source, ranges));
      expect(codeState(e).mixed, JSON.stringify(ranges)).toBe(true);
      expect(codeState(e).current).toBe(null);
      expectKept(e, () => setCodeBlockLanguage(e.view, 'css'));
    }
    // Both fences are shown as the selection's (mixed), never as ordinary text.
    expect(codeState(parsed(blocks(many, [[0, many.length]])))).toMatchObject({ blocks: 2, options: ['js', 'python'], mixed: true });
  });

  it('partial fence-boundary crossings stay declined, tilde fences too', () => {
    const tilde = 'Lead\n\n~~~js\nfirst\n~~~\n\nTail';
    for (const [source, range] of [
      [doc, [5, pos(doc, 'print')]],
      [doc, [pos(doc, 'print'), doc.length - 2]],
      [tilde, [1, pos(tilde, 'first', 2)]],
      [tilde, [pos(tilde, 'first', 2), tilde.length]],
    ]) {
      const e = parsed(blocks(source, [range]));
      expect(codeState(e).mixed).toBe(true);
      expectKept(e, () => setCodeBlockLanguage(e.view, 'css'));
    }
  });

  it('text on a fence’s own line (before an indented fence) is not ordinary text', () => {
    const source = 'a\n   ```js\nx\n   ```';
    const e = parsed(blocks(source, [[0, 3]]));
    expectKept(e, () => setCodeBlockLanguage(e.view, 'css'));
  });

  it('an exact whole fence, a caret and part of its content still change its language', () => {
    for (const range of [[fenceFrom, fenceTo], [fenceTo, fenceFrom], [pos(doc, 'print', 2), pos(doc, 'print', 2)], [pos(doc, 'Hello'), pos(doc, 'Hello', 5)]]) {
      const e = parsed(blocks(doc, [range]));
      expect(codeState(e)).toMatchObject({ current: 'python', mixed: false, partial: false });
      const texts = selectedTexts(e);
      expect(setCodeBlockLanguage(e.view, 'js')).toBe(true);
      expect(e.text()).toBe(doc.replace('```python', '```js'));
      expect(selectedTexts(e)).toEqual(texts.map((text) => text.replace('```python', '```js')));
      expect(e.ranges()[0][0] > e.ranges()[0][1]).toBe(range[0] > range[1]);
      expect(e.depth()).toBe(1);
    }
    const tilde = '~~~python\ny\n~~~';
    const t = parsed(blocks(tilde, [[0, tilde.length]]));
    setCodeBlockLanguage(t.view, 'json');
    expect(t.text()).toBe('~~~json\ny\n~~~');
  });

  it('ordinary text with no fence still becomes a code block', () => {
    const source = 'Ordinary text before.\n\nOrdinary text after.';
    for (const range of [[0, source.length], [source.length, 0]]) {
      const e = parsed(blocks(source, [range]));
      expect(codeState(e)).toMatchObject({ blocks: 0, mixed: false, current: null });
      expect(setCodeBlockLanguage(e.view, 'js')).toBe(true);
      expect(e.text()).toBe(`\`\`\`js\n${source}\n\`\`\``);
      expect(e.depth()).toBe(1);
    }
    // Text after a fence, not touching it, too.
    const after = pos(doc, 'Ordinary text after');
    const e = parsed(blocks(doc, [[after, doc.length]]));
    expect(setCodeBlockLanguage(e.view, 'js')).toBe(true);
    expect(e.text()).toBe(doc.replace('Ordinary text after.', '```js\nOrdinary text after.\n```'));
  });
});

describe('UX-WP02-C-F1 F4: a new code block for several selections is declined', () => {
  const doc = 'one\n\ntwo';

  it('the reported forward and backward selections, either primary', () => {
    for (const main of [0, 1]) {
      const e = parsed(blocks(doc, [[0, 3], [8, 5]], main));
      expectKept(e, () => setCodeBlockLanguage(e.view, 'js'));
      expect(e.ranges()).toEqual([[0, 3], [8, 5]]);
      expect(e.main()).toBe(main);
    }
  });

  it('several carets, several ranges, or a fence and text', () => {
    const fenced = 'one\n\n```py\nx\n```';
    for (const [source, ranges, main] of [
      [doc, [[1, 1], [6, 6]], 0],
      [doc, [[1, 1], [6, 6]], 1],
      [doc, [[0, 1], [5, 7]], 1],
      [doc, [[2, 0], [7, 5]], 0],
      [fenced, [[1, 1], [pos(fenced, 'x'), pos(fenced, 'x')]], 1],
      [fenced, [[0, 3], [pos(fenced, 'x'), pos(fenced, 'x', 1)]], 0],
    ]) {
      const e = parsed(blocks(source, ranges, main));
      expectKept(e, () => setCodeBlockLanguage(e.view, 'js'));
    }
  });

  it('one selection still makes a block; selections in existing blocks still change them', () => {
    const one = parsed(blocks(doc, [[3, 0]]));
    expect(setCodeBlockLanguage(one.view, 'js')).toBe(true);
    expect(one.text()).toBe('```js\none\n```\n\ntwo');
    expect(one.depth()).toBe(1);
    // Two selections in one block (a range and a caret apart from it), one in another.
    const fenced = '```py\nfirst more\n```\n\n~~~js\nsecond\n~~~';
    const changed = '```bash\nfirst more\n```\n\n~~~bash\nsecond\n~~~';
    const ranges = [[pos(fenced, 'first'), pos(fenced, 'first', 5)], [pos(fenced, 'more', 2), pos(fenced, 'more', 2)], [pos(fenced, 'second', 6), pos(fenced, 'second')]];
    const e = parsed(blocks(fenced, ranges, 2));
    expect(setCodeBlockLanguage(e.view, 'bash')).toBe(true);
    expect(e.text()).toBe(changed);
    expect(selectedTexts(e)).toEqual(['first', '', 'second']);
    expect(e.ranges()[2][0] > e.ranges()[2][1]).toBe(true);
    expect(e.main()).toBe(2);
    expect(e.depth()).toBe(1);
    expect(e.dispatched).toHaveLength(1);
    e.undo();
    expect(e.text()).toBe(fenced);
    expect(e.ranges()).toEqual(ranges);
    expect(e.main()).toBe(2);
    e.redo();
    expect(e.text()).toBe(changed);
  });
});

describe('UX-WP02-C-F1 F3: bracketed text no definition matches is text to Link', () => {
  it('the reported `[x]`: a link labelled [x], as the renderer shows it', () => {
    for (const range of [[0, 3], [3, 0]]) {
      const e = parsed(blocks('[x]', [range]));
      expect(insertLink(e.view)).toBe(true);
      expect(e.text()).toBe('[[x]](https://)');
      expect(selectedTexts(e)).toEqual(['https://']);
      expect(e.depth()).toBe(1);
    }
    expect(html('[x]')).toContain('<p>[x]</p>');
    expect(html('[[x]](https://example.com)')).toContain('<a href="https://example.com"');
    expect(html('[[x]](https://example.com)')).toContain('>[x]</a>');
  });

  it('a caret in it, text within its label, or a selection holding it and more', () => {
    for (const [source, range, result, label] of [
      ['[x]', [1, 1], '[[link text](https://)x]', null],
      ['[abc]', [2, 3], '[a[b](https://)c]', '>b</a>c]'],
      ['see [x] now', [0, 11], '[see [x] now](https://)', '>see [x] now</a>'],
      ['[x]\n\n[y]: /a', [0, 3], '[[x]](https://)\n\n[y]: /a', '>[x]</a>'],
    ]) {
      const e = parsed(blocks(source, [range]));
      expect(insertLink(e.view), source).toBe(true);
      expect(e.text()).toBe(result);
      if (label) expect(html(e.text().replace('(https://)', '(https://e.com)'))).toContain(label);
    }
    // Several such selections each make a link.
    const e = parsed(blocks('[a] and [b]', [[0, 3], [8, 11]], 1));
    expect(insertLink(e.view)).toBe(true);
    expect(e.text()).toBe('[[a]](https://) and [[b]](https://)');
    expect(e.main()).toBe(1);
  });

  it('a defined shortcut reference, wherever and however its label is written, is declined', () => {
    for (const [source, link] of [
      ['[x]\n\n[x]: https://example.com', '[x]'],
      ['[x]: https://example.com\n\n[x]', '\n[x]'],
      ['[X]\n\n[x]: /a', '[X]'],
      ['[x]\n\n[X]: /a', '[x]'],
      ['[a  b]\n\n[A b]: /a', '[a  b]'],
      ['[a\nb]\n\n[a b]: /a', '[a\nb]'],
      ['> [x]: /a\n\n[x]', '\n[x]'],
      ['- [x]: /a\n\n[x]', '\n[x]'],
    ]) {
      expect(html(source), source).toContain('<a href=');
      const from = pos(source, link, link.startsWith('\n') ? 1 : 0);
      const to = from + link.trimStart().length;
      for (const range of [[from, to], [to, from], [from + 1, from + 1], [from + 1, to - 1]]) {
        const e = parsed(blocks(source, [range]));
        expectKept(e, () => insertLink(e.view));
      }
    }
  });

  it('unsure labels or definitions, and definition-like text, are declined', () => {
    for (const [source, range] of [
      ['[x]\n\n[café]: /a', [0, 3]],
      ['[é]', [0, 3]],
      ['[x\\]]', [0, 5]],
      ['[x]\n\n```\n[x]: /a\n```', [0, 3]],
    ]) {
      const e = parsed(blocks(source, [range]));
      expectKept(e, () => insertLink(e.view));
    }
  });

  it('only part of its brackets is declined', () => {
    for (const range of [[0, 2], [1, 3], [1, 5], [5, 2]]) {
      const e = parsed(blocks('[x] y', [range]));
      expectKept(e, () => insertLink(e.view));
    }
  });

  it('full and collapsed references, autolinks and images stay declined', () => {
    for (const [source, range] of [
      ['[a][x]\n\n[x]: /a', [0, 6]],
      ['[a][x]\n\n[x]: /a', [1, 1]],
      ['[x][]\n\n[x]: /a', [0, 5]],
      ['[x][]\n\n[x]: /a', [1, 1]],
      ['<https://a.com>', [3, 3]],
      ['<https://a.com>', [0, 15]],
      ['![x](a.png)', [2, 2]],
      ['![x](a.png)', [2, 3]],
      ['see [a](/b) here', [0, 6]],
    ]) {
      const e = parsed(blocks(source, [range]));
      expectKept(e, () => insertLink(e.view));
    }
  });

  it('an inline link’s destination is still selected beside literal bracketed text', () => {
    const e = parsed(caretIn('[x] and [a](https://e.com "T")', 'a]', 0));
    expectDestinations(e, ['https://e.com']);
  });
});

// UX-WP02-C-F2: the parse reads `[[x]](dest)` as a shortcut-shaped `[x]` and
// separate text (no node joins the outer brackets to the destination), yet the
// renderer shows one link labelled [x]. Link declines anywhere in such a
// bracket-label link instead of making a link inside it.
describe('UX-WP02-C-F2: an existing link whose label is bracketed text is never broken', () => {
  const doc = '[[x]](https://example.com)';
  const declined = (source, ranges, main = 0) => {
    const e = parsed(blocks(source, ranges, main));
    expectKept(e, () => insertLink(e.view));
    expect(e.text()).toBe(source);
    return e;
  };

  it('the reported reproductions: a caret at 2 or 8, and the selection [2,3]', () => {
    expect(html(doc)).toContain('<a href="https://example.com">[x]</a>');
    for (const range of [[2, 2], [8, 8], [2, 3]]) {
      const e = declined(doc, [range]);
      expect(e.ranges()).toEqual([range]);
      expect(html(e.text())).toContain('<a href="https://example.com">[x]</a>');
    }
  });

  it('every caret strictly inside it, backward selections, and the whole link', () => {
    for (let at = 1; at < doc.length; at += 1) declined(doc, [[at, at]]);
    for (const range of [[3, 2], [20, 8], [0, doc.length], [doc.length, 0], [0, 1], [25, 26], [4, 6], [1, 4]]) {
      declined(doc, [range]);
    }
  });

  it('other labels and destinations: relative, titled, angle-bracketed, empty, nested and references', () => {
    for (const [source, needles] of [
      ['See [[draft notes]](../notes/plan.md#next) now', ['draft', 'notes]', '](', '../', 'plan', '#next']],
      ['[[a] more](b.md)', ['a]', 'more', 'b.md']],
      ['[more [a]](b.md)', ['more', 'a]', '](', 'b.md']],
      ['[[[x]]](a.md)', ['x', ']]', 'a.md']],
      ['[[x]](a.md "Title (t)")', ['x', 'a.md', 'Title', '(t)']],
      ['[[x]](<my file.md>)', ['x', 'my', 'file']],
      ['[[x]](a\\)b)', ['x', 'a\\', ')b']],
      ['[[x]](a(b)c)', ['x', '(b', 'c)']],
      ['[[x]]()', ['x', '()']],
      ['[*[x]*](a.md)', ['x', 'a.md']],
      ['> - [[x]](https://e.org/p)', ['x', 'e.org']],
      ['[[x]][r]\n\n[r]: /a', ['x', '][', 'r]\n']],
    ]) {
      for (const needle of needles) {
        declined(source, [[pos(source, needle, 1), pos(source, needle, 1)]]);
        declined(source, [[pos(source, needle, needle.length), pos(source, needle)]]);
      }
    }
    expect(html('See [[draft notes]](../notes/plan.md#next) now')).toContain('>[draft notes]</a>');
    expect(html('[[[x]]](a.md)')).toContain('>[[x]]</a>');
  });

  it('several selections, one of them in such a link: declined, every selection kept', () => {
    const source = `plain ${doc} [Docs](https://d.com)`;
    const at = pos(source, 'example');
    declined(source, [[0, 5], [at, at]], 1);
    declined(source, [[pos(source, 'Docs', 1), pos(source, 'Docs', 1)], [at + 3, at]], 0);
    declined(source, [[pos(source, 'x]'), pos(source, 'x]', 1)], [0, 0]], 1);
  });

  it('ordinary source and links outside it keep working', () => {
    const source = `plain ${doc} [Docs](https://d.com) text`;
    // An ordinary inline link beside it still selects its destination.
    expectDestinations(parsed(caretIn(source, 'Docs', 1)), ['https://d.com']);
    // Text before and after it, and carets at its edges, still make links.
    for (const [range, result] of [
      [[0, 5], `[plain](https://) ${doc} [Docs](https://d.com) text`],
      [[source.length - 4, source.length], `plain ${doc} [Docs](https://d.com) [text](https://)`],
      [[6, 6], `plain [link text](https://)${doc} [Docs](https://d.com) text`],
      [[6 + doc.length, 6 + doc.length], `plain ${doc}[link text](https://) [Docs](https://d.com) text`],
    ]) {
      const e = parsed(blocks(source, [range]));
      expect(insertLink(e.view)).toBe(true);
      expect(e.text()).toBe(result);
      expect(e.depth()).toBe(1);
    }
    // Bracketed text with no destination after it stays text to Link.
    for (const [source2, range, result] of [
      ['[[x]] y', [1, 4], '[[[x]](https://)] y'],
      ['[x] (a)', [0, 3], '[[x]](https://) (a)'],
    ]) {
      const e = parsed(blocks(source2, [range]));
      expect(insertLink(e.view), source2).toBe(true);
      expect(e.text()).toBe(result);
    }
  });

  it('literal [x] still becomes [[x]](https://), and the completed link is then kept', () => {
    for (const source of ['[x]', '[x]\n\n[y]: /y']) {
      const e = parsed(blocks(source, [[0, 3]]));
      expect(insertLink(e.view)).toBe(true);
      expect(e.text()).toBe(source.replace('[x]', '[[x]](https://)'));
      expect(selectedTexts(e)).toEqual(['https://']);
      const { from, to } = e.view.state.selection.main;
      e.view.dispatch({ changes: { from, to, insert: 'https://example.com' }, userEvent: 'input.type' });
      const completed = source.replace('[x]', doc);
      expect(e.text()).toBe(completed);
      expect(html(completed)).toContain('<a href="https://example.com">[x]</a>');
      for (const range of [[2, 2], [8, 8], [2, 3], [3, 2]]) declined(completed, [range]);
    }
  });
});

// UX-WP02-C-F3: the parse may read the bracketed label of `[[x][y]](dest)` or
// `[[x][]](dest)` as a full or collapsed reference (`[x][y]`, `[x][]`), not a
// shortcut, yet the renderer still shows one link labelled with that text.
// Such Link nodes anchor the same protection: Link declines anywhere in the
// outer link, for every selection, changing nothing.
describe('UX-WP02-C-F3: reference-shaped bracketed labels are protected too', () => {
  const declined = (source, ranges, main = 0) => {
    const e = parsed(blocks(source, ranges, main));
    const rendered = html(source);
    expectKept(e, () => insertLink(e.view));
    expect(e.text()).toBe(source);
    expect(html(e.text())).toBe(rendered);
    return e;
  };

  it('the reported reproductions: [[x][y]] at 12 and 1, and [[x][]]', () => {
    const full = '[[x][y]](https://example.com)';
    expect(html(full)).toContain('<a href="https://example.com">[x][y]</a>');
    for (const at of [12, 1]) declined(full, [[at, at]]);
    const collapsed = '[[x][]](https://example.com)';
    expect(html(collapsed)).toContain('<a href="https://example.com">[x][]</a>');
    for (const at of [1, 2, 4, 5, 6, 7, 12]) declined(collapsed, [[at, at]]);
  });

  it('every caret strictly inside, partial, backward and whole selections', () => {
    for (const doc of ['[[x][y]](https://example.com)', '[[x][]](https://example.com)']) {
      for (let at = 1; at < doc.length; at += 1) declined(doc, [[at, at]]);
      const end = doc.length;
      for (const range of [[0, end], [end, 0], [0, 1], [end - 1, end], [2, 5], [5, 2], [3, 12], [12, 3], [1, end - 1], [10, end]]) {
        declined(doc, [range]);
      }
    }
  });

  it('other labels, destinations and bracket groups', () => {
    for (const [source, needles, label] of [
      ['See [[draft][notes]](../notes/plan.md#next) now', ['draft', '][', 'notes', '../', 'plan', '#next'], '>[draft][notes]</a>'],
      ['[[a][b][c][d]](d.md)', ['a]', 'b]', 'c]', '][d', 'd]', 'd.md'], '>[a][b][c][d]</a>'],
      ['[[a][b][c]](d.md)', ['a]', 'b]', 'c]', 'd.md'], '>[a][b][c]</a>'],
      ['[[a][][b][]](d.md)', ['a]', '[]', 'b]', 'd.md'], '>[a][][b][]</a>'],
      ['[pre [a][b] post](../p.md)', ['pre', 'a]', 'b]', 'post', '../p'], '>pre [a][b] post</a>'],
      ['[[x][y]](a.md "Title (t)")', ['x]', 'y]', 'a.md', 'Title', '(t)'], 'title="Title (t)">[x][y]</a>'],
      ['[[x][y]](<my file.md>)', ['x]', 'y]', 'my', 'file'], '>[x][y]</a>'],
      ['[[x][]](a(b)c)', ['x]', '[]', '(b', 'c)'], '>[x][]</a>'],
      ['[[x][y]]()', ['x]', 'y]', '()'], '>[x][y]</a>'],
      ['[*[x][y]*](a.md)', ['x]', 'y]', 'a.md'], '<em>[x][y]</em></a>'],
      ['> - [[x][]](https://e.org/p)', ['x]', '[]', 'e.org'], '>[x][]</a>'],
      ['[[a][b]][r]\n\n[r]: /r', ['a]', 'b]', '][r', 'r]\n'], '<a href="/r">[a][b]</a>'],
    ]) {
      expect(html(source), source).toContain(label);
      for (const needle of needles) {
        declined(source, [[pos(source, needle, 1), pos(source, needle, 1)]]);
        declined(source, [[pos(source, needle, needle.length), pos(source, needle)]]);
      }
    }
    // An inner full reference that a definition does match is still declined,
    // never edited as if the outer destination were safe.
    const defined = '[[x][y]](https://e.com)\n\n[y]: /y';
    declined(defined, [[pos(defined, 'e.com'), pos(defined, 'e.com')]]);
  });

  it('several selections, one of them in such a link: declined, every selection kept', () => {
    const doc = '[[x][y]](https://example.com)';
    const source = `plain ${doc} [Docs](https://d.com)\n\nother [[a][]](b.md) text`;
    const at = pos(source, 'example');
    declined(source, [[0, 5], [at, at]], 1);
    declined(source, [[pos(source, 'Docs', 1), pos(source, 'Docs', 1)], [at + 3, at]], 0);
    declined(source, [[pos(source, 'b.md', 2), pos(source, 'b.md')], [0, 0]], 1);
    declined(source, [[0, 5], [pos(source, 'text'), source.length], [pos(source, 'a]'), pos(source, 'a]')]], 2);
  });

  it('touching edges, other text and an ordinary link beside it keep working', () => {
    const doc = '[[x][y]](https://example.com)';
    const source = `plain ${doc} [Docs](https://d.com) text`;
    expectDestinations(parsed(caretIn(source, 'Docs', 1)), ['https://d.com']);
    expectDestinations(parsed(caretIn(source, 'd.com', 1)), ['https://d.com']);
    for (const [range, result] of [
      [[0, 5], `[plain](https://) ${doc} [Docs](https://d.com) text`],
      [[source.length - 4, source.length], `plain ${doc} [Docs](https://d.com) [text](https://)`],
      [[6, 6], `plain [link text](https://)${doc} [Docs](https://d.com) text`],
      [[6 + doc.length, 6 + doc.length], `plain ${doc}[link text](https://) [Docs](https://d.com) text`],
      [[0, 6], `[plain ](https://)${doc} [Docs](https://d.com) text`],
      [[6 + doc.length, 6 + doc.length + 1], `plain ${doc}[ ](https://)[Docs](https://d.com) text`],
    ]) {
      const e = parsed(blocks(source, [range]));
      expect(insertLink(e.view)).toBe(true);
      expect(e.text()).toBe(result);
      expect(e.depth()).toBe(1);
      expect(html(e.text())).toContain('<a href="https://example.com">[x][y]</a>');
    }
    // A paragraph of its own beside one: Link works there as before.
    const apart = `${doc}\n\nordinary words`;
    const e = parsed(blocks(apart, [[pos(apart, 'ordinary'), apart.length]]));
    expect(insertLink(e.view)).toBe(true);
    expect(e.text()).toBe(`${doc}\n\n[ordinary words](https://)`);
  });
});

// UX-WP02-C-F3 (P3): the protection reads only blocks a selection can reach,
// and reads each such block once, however many bracketed labels it holds.
describe('UX-WP02-C-F3: bracket-label protection reads only reachable blocks, once each', () => {
  const many = Array.from({ length: 200 }, () => '[x]').join(' ');
  const read = (doc, ranges) => {
    const state = EditorState.create({
      doc,
      selection: EditorSelection.create(ranges.map(([a, h]) => EditorSelection.range(a, h))),
      extensions: [markdown({ base: markdownLanguage }), EditorState.allowMultipleSelections.of(true)],
    });
    return bracketLabelLinkSpans(state, ensureSyntaxTree(state, doc.length, 5000), state.selection.ranges);
  };

  it('an unrelated paragraph of bracketed labels is not read', () => {
    const doc = `${many}\n\nordinary`;
    const work = read(doc, [[doc.length - 8, doc.length]]);
    expect(work).toMatchObject({ anchors: 0, spans: [] });
    expect(work.blocks).toHaveLength(0);
  });

  it('the selected paragraph is read once for all its labels', () => {
    const doc = `${many} ordinary`;
    const work = read(doc, [[doc.length - 8, doc.length]]);
    expect(work.anchors).toBe(200);
    expect(work.blocks).toEqual([{ from: 0, to: doc.length }]);
    expect(work.spans).toEqual([]);
  });

  it('every selection’s block is read, each once, and none other (gamma holds no labels)', () => {
    const doc = `alpha [[x]](a.md)\n\n${many}\n\nbeta [[y][z]](b.md) [[w][]](c.md)\n\n${many}\n\ngamma`;
    const beta = pos(doc, 'beta');
    const work = read(doc, [[0, 0], [beta, beta + 2], [beta + 3, beta + 1], [doc.length - 2, doc.length]]);
    expect(work.blocks).toEqual([{ from: 0, to: pos(doc, 'a.md)', 5) }, { from: beta, to: pos(doc, 'c.md)', 5) }]);
    expect(work.anchors).toBe(3);
    expect(work.spans).toEqual([
      { from: pos(doc, '[[x]'), to: pos(doc, 'a.md)', 5) },
      { from: pos(doc, '[[y]'), to: pos(doc, 'b.md)', 5) },
      { from: pos(doc, '[[w]'), to: pos(doc, 'c.md)', 5) },
    ]);
  });

  it('a selection in a destination, or around a whole link, reads the link’s block', () => {
    const doc = 'before\n\n[[x][y]](https://example.com)\n\nafter';
    const inside = pos(doc, 'example', 2);
    for (const ranges of [[[inside, inside]], [[0, doc.length]], [[doc.length, 3]], [[3, 3], [inside + 1, inside]]]) {
      const work = read(doc, ranges);
      expect(work.anchors).toBe(1);
      expect(work.spans).toEqual([{ from: pos(doc, '[[x]'), to: pos(doc, '.com)', 5) }]);
    }
  });
});

// WP03A: Horizontal rule. A `---` line of its own, never under a paragraph
// line (a Setext heading), never splitting a block, never inside a list,
// quote or code; checked against Markdown's parse, one Undo step.
describe('WP03A: Horizontal rule', () => {
  const caret = (e) => e.view.state.selection.main.head;

  it('goes after the paragraph holding the caret, which stays where it was', () => {
    const source = 'Intro text\nmore\n\nNext';
    const e = editor('Intro te⟨xt\nmore\n\nNext');
    expect(insertHorizontalRule(e.view)).toBe(true);
    expect(e.text()).toBe('Intro text\nmore\n\n---\n\nNext');
    expect(caret(e)).toBe(8);
    expect(e.depth()).toBe(1);
    expect(html(e.text())).toBe('<p>Intro text<br />\nmore</p>\n<hr />\n<p>Next</p>\n');
    e.undo();
    expect(e.text()).toBe(source);
    expect(caret(e)).toBe(8);
    e.redo();
    expect(e.text()).toBe('Intro text\nmore\n\n---\n\nNext');
  });

  it('never turns the line above it into a Setext heading', () => {
    const e = editor('Title⟨');
    insertHorizontalRule(e.view);
    expect(e.text()).toBe('Title\n\n---');
    expect(html(e.text())).toBe('<p>Title</p>\n<hr />\n');
    // A heading (or text) directly below gets a blank line after the rule too.
    const below = editor('Para⟨\n# Next');
    insertHorizontalRule(below.view);
    expect(below.text()).toBe('Para\n\n---\n\n# Next');
    expect(html(below.text())).toBe('<p>Para</p>\n<hr />\n<h1>Next</h1>\n');
  });

  it('takes a blank line, with blank lines around it, and the caret follows it', () => {
    const e = editor('One\n⟨\nTwo');
    insertHorizontalRule(e.view);
    expect(e.text()).toBe('One\n\n---\n\nTwo');
    expect(caret(e)).toBe('One\n\n---'.length);
    expect(html(e.text())).toBe('<p>One</p>\n<hr />\n<p>Two</p>\n');
    // Already between blank lines: nothing more is added.
    const spaced = editor('One\n\n⟨\n\nTwo');
    insertHorizontalRule(spaced.view);
    expect(spaced.text()).toBe('One\n\n---\n\nTwo');
    // An empty note.
    const empty = editor('⟨');
    insertHorizontalRule(empty.view);
    expect(empty.text()).toBe('---');
    expect(caret(empty)).toBe(3);
    // Spaces on the blank line are kept, after the rule.
    const spaces = editor('One\n\n⟨  \n\nTwo');
    insertHorizontalRule(spaces.view);
    expect(spaces.text()).toBe('One\n\n---  \n\nTwo');
    expect(html(spaces.text())).toBe('<p>One</p>\n<hr />\n<p>Two</p>\n');
  });

  it('goes after a whole heading, Setext heading, rule or table', () => {
    const atx = editor('# He⟨ad\nbody');
    insertHorizontalRule(atx.view);
    expect(atx.text()).toBe('# Head\n\n---\n\nbody');
    const setext = editor('Ti⟨tle\n===\n');
    insertHorizontalRule(setext.view);
    expect(setext.text()).toBe('Title\n===\n\n---\n');
    expect(html(setext.text())).toBe('<h1>Title</h1>\n<hr />\n');
    const rule = editor('***⟨');
    insertHorizontalRule(rule.view);
    expect(rule.text()).toBe('***\n\n---');
    const table = editor('| A |\n| - |\n| ⟨1 |\n\nAfter');
    insertHorizontalRule(table.view);
    expect(table.text()).toBe('| A |\n| - |\n| 1 |\n\n---\n\nAfter');
    expect(count(html(table.text()), /<hr \/>/g)).toBe(1);
    expect(count(html(table.text()), /<table>/g)).toBe(1);
  });

  it('is declined in code, quotes, lists and HTML, and with several selections', () => {
    for (const source of [
      '```\nco⟨de\n```',
      '```\na\n⟨\nb\n```',
      '```\na\n⟨',
      '    indented ⟨code',
      '> quo⟨te',
      '- it⟨em',
      '1. it⟨em',
      '- a\n⟨\n- b',
      '> a\n>⟨\n> b',
      '<div>\n⟨x\n</div>',
    ]) {
      const e = editor(source);
      const before = e.view.state;
      expect(insertHorizontalRule(e.view), source).toBe(false);
      expect(e.view.state, source).toBe(before);
      expect(e.depth(), source).toBe(0);
    }
    const multi = editor('one⟨\n\ntwo');
    multi.view.dispatch({ selection: EditorSelection.create([EditorSelection.cursor(3), EditorSelection.cursor(8)]) });
    const before = multi.view.state;
    expect(insertHorizontalRule(multi.view)).toBe(false);
    expect(multi.view.state).toBe(before);
  });

  it('keeps a selection’s text, direction and primary place', () => {
    const e = editor('Alpha beta\n\nNext');
    e.view.dispatch({ selection: EditorSelection.single(9, 2) });
    insertHorizontalRule(e.view);
    expect(e.text()).toBe('Alpha beta\n\n---\n\nNext');
    expect(e.view.state.selection.main.anchor).toBe(9);
    expect(e.view.state.selection.main.head).toBe(2);
    // A selection ending at the next line's start keeps exactly its text.
    const line = editor('⟨One\n⟩\nTwo');
    insertHorizontalRule(line.view);
    expect(line.text()).toBe('One\n\n---\n\nTwo');
    expect(line.selected()).toBe('One\n');
    // Across paragraphs: after the paragraph the selection ends in.
    const across = editor('A⟨a\n\nB⟩b\n\nC');
    insertHorizontalRule(across.view);
    expect(across.text()).toBe('Aa\n\nBb\n\n---\n\nC');
    expect(across.selected()).toBe('a\n\nB');
    // A rule that would land inside the selection is declined, not absorbed.
    const inside = editor('⟨One\n\n⟩Two');
    const before = inside.view.state;
    expect(insertHorizontalRule(inside.view)).toBe(false);
    expect(inside.view.state).toBe(before);
  });

  it('keeps escaped and literal text around it unchanged', () => {
    const source = 'a \\*not\\* *em* `code ---`';
    const e = editor(`${source}⟨\n\n\\---`);
    insertHorizontalRule(e.view);
    expect(e.text()).toBe(`${source}\n\n---\n\n\\---`);
    expect(e.text()).toContain('\\*not\\*');
    expect(count(html(e.text()), /<hr \/>/g)).toBe(1);
  });

  it('has its help topic, and a rule in the source shows it', () => {
    expect(MARKDOWN_HELP.rule).toMatchObject({ name: 'Horizontal rule', example: '---' });
    expect(MARKDOWN_HELP.rule.shortcut).toBeUndefined();
    const state = EditorState.create({ doc: 'a\n\n---\n\nb', extensions: [markdown({ base: markdownLanguage })] });
    ensureSyntaxTree(state, state.doc.length, 1000);
    expect(markdownHelpContextAt(state, 4)).toEqual({ topic: 'rule', detail: '' });
    expect(markdownHelpContextAt(state, 0)).toBe(null);
  });
});

// WP03A-F1: CodeMirror reads raw HTML blocks that CreatorCrate's renderer
// (raw HTML off) reads as paragraph text, so their boundaries differ. A rule
// is never placed where that ambiguity reaches: from the first HTML-like
// block, or the block directly above it with no blank line between.
describe('WP03A-F1: Horizontal rule and raw HTML boundaries', () => {
  // A refusal changes nothing: the same state object (source, every range,
  // direction, primary), no dispatch, and the history as it was.
  function expectRefused(e, label) {
    let dispatches = 0;
    const dispatch = e.view.dispatch;
    e.view.dispatch = (spec) => { dispatches += 1; dispatch(spec); };
    const before = e.view.state;
    const depth = e.depth();
    expect(insertHorizontalRule(e.view), label).toBe(false);
    expect(e.view.state, label).toBe(before);
    expect(dispatches, label).toBe(0);
    expect(e.depth(), label).toBe(depth);
  }

  it('reproduction A: refuses after an HTML-like line that opens a rendered fence', () => {
    const source = '<div>\n```\nx\n\n';
    const e = editor(`${source}⟨`);
    expectRefused(e, 'A');
    expect(e.text()).toBe(source);
    expect(e.view.state.selection.main.head).toBe(source.length);
    // The renderer reads the fence as open to the end: the former insertion
    // (`---` on the last line) would have been literal code, not a rule.
    expect(html(source)).toBe('<p>&lt;div&gt;</p>\n<pre><code>x\n\n</code></pre>\n');
    expect(html(`${source}---`)).toBe('<p>&lt;div&gt;</p>\n<pre><code>x\n\n---</code></pre>\n');
  });

  it('reproduction B: refuses to split a hard-broken paragraph the renderer keeps whole', () => {
    const source = 'a  \n<div>';
    const e = editor('⟨a  \n<div>'.replace('⟨a', 'a⟨'));
    expectRefused(e, 'B');
    expect(e.text()).toBe(source);
    expect(html(source)).toBe('<p>a<br />\n&lt;div&gt;</p>\n');
    // The former insertion split it into two paragraphs around a rule.
    expect(html('a  \n\n---\n\n<div>')).toBe('<p>a</p>\n<hr />\n<p>&lt;div&gt;</p>\n');
  });

  it('refuses after HTML-like blocks of other kinds that open a fence', () => {
    for (const source of [
      '<pre>\n```\n⟨\n\nmore',
      '<section>\n~~~\nx\n\n⟨',
      '<table>\n```\n\nPara⟨graph',
      '<!-- note\n~~~\n-->\n\nPara⟨',
      '<?x\n```\n?>\n\n⟨',
      '<![CDATA[\n```\n]]>\n\n⟨',
    ]) {
      const doc = source.replace('⟨', '');
      // The renderer reads everything after the marker as code.
      expect(html(doc), source).toMatch(/<pre><code>/);
      expect(html(doc), source).not.toMatch(/<hr \/>/);
      expectRefused(editor(source), source);
    }
  });

  it('refuses after ambiguous context followed by ordinary text', () => {
    // Ordinary text is code to the renderer after an HTML-like line and a fence.
    const source = '<div>\n```\n\nordinary text';
    expect(html(source)).toBe('<p>&lt;div&gt;</p>\n<pre><code>\nordinary text</code></pre>\n');
    expectRefused(editor('<div>\n```\n\nordinary⟨ text'), 'ordinary');
    expectRefused(editor('<div>\n```\n\n⟨ordinary text⟩'), 'forward');
    const backward = editor('<div>\n```\n\nordinary text');
    backward.view.dispatch({ selection: EditorSelection.single(source.length, source.length - 4) });
    expectRefused(backward, 'backward');
    expect(backward.view.state.selection.main.anchor).toBe(source.length);
    expect(backward.view.state.selection.main.head).toBe(source.length - 4);
    // A list the HTML-like block hides from CodeMirror: the blank line is the
    // list's own to the renderer.
    expect(html('<section>\n- a\n\n\n\n  b')).toMatch(/<li>\n<p>a<\/p>\n<p>b<\/p>/);
    expectRefused(editor('<section>\n- a\n\n⟨\n\n  b'), 'list');
  });

  it('refuses in a block directly above HTML-like text, at every caret and selection', () => {
    for (const source of ['line  \n<pre>', 'line  \n<!-- c -->', 'line\n<div>\n\nnext', '# Head\n<table>']) {
      const doc = source;
      const first = doc.indexOf('\n');
      for (const [anchor, head] of [[0, 0], [2, 2], [first, first], [0, first], [first, 1]]) {
        const e = editor(doc);
        e.view.dispatch({ selection: EditorSelection.single(anchor, head) });
        expectRefused(e, `${source} ${anchor}-${head}`);
        expect(e.view.state.selection.main.anchor).toBe(anchor);
        expect(e.view.state.selection.main.head).toBe(head);
      }
    }
    // Hard break kept within one rendered paragraph.
    expect(html('line  \n<pre>')).toBe('<p>line<br />\n&lt;pre&gt;</p>\n');
  });

  it('keeps the existing history and edits on refusal, with several selections too', () => {
    const e = editor('a  \n<div>⟨');
    e.view.dispatch({ changes: { from: 0, insert: 'z' }, userEvent: 'input' });
    expect(e.depth()).toBe(1);
    e.view.dispatch({ selection: EditorSelection.create([EditorSelection.cursor(2), EditorSelection.range(9, 5)], 1) });
    expectRefused(e, 'multi');
    expect(e.text()).toBe('za  \n<div>');
    expect(e.view.state.selection.mainIndex).toBe(1);
    e.view.dispatch({ selection: EditorSelection.single(2) });
    expectRefused(e, 'single');
    e.undo();
    expect(e.text()).toBe('a  \n<div>');
  });

  it('still inserts a rule before separated HTML-like text and beside inline HTML', () => {
    const cases = [
      ['Para⟨\n\n<div>\n```', 'Para\n\n---\n\n<div>\n```', '<p>Para</p>\n<hr />\n<p>&lt;div&gt;</p>\n<pre><code></code></pre>\n'],
      ['Para\n⟨\n<div>', 'Para\n\n---\n\n<div>', '<p>Para</p>\n<hr />\n<p>&lt;div&gt;</p>\n'],
      ['a  \nb⟨  \n\n<div>', 'a  \nb  \n\n---\n\n<div>', '<p>a<br />\nb</p>\n<hr />\n<p>&lt;div&gt;</p>\n'],
      ['# H⟨\npara\n<div>', '# H\n\n---\n\npara\n<div>', '<h1>H</h1>\n<hr />\n<p>para<br />\n&lt;div&gt;</p>\n'],
      ['Text <span>x</span> y⟨\n\nnext', 'Text <span>x</span> y\n\n---\n\nnext', '<p>Text &lt;span&gt;x&lt;/span&gt; y</p>\n<hr />\n<p>next</p>\n'],
      ['<notatag⟨', '<notatag\n\n---', '<p>&lt;notatag</p>\n<hr />\n'],
    ];
    for (const [marked, expected, rendered] of cases) {
      const e = editor(marked);
      const source = e.text();
      const before = html(source);
      expect(insertHorizontalRule(e.view), marked).toBe(true);
      expect(e.text(), marked).toBe(expected);
      expect(e.depth(), marked).toBe(1);
      expect(html(e.text()), marked).toBe(rendered);
      // Only the rule is new: removing it renders the original blocks.
      expect(html(e.text()).replace('<hr />\n', ''), marked).toBe(before);
      e.undo();
      expect(e.text(), marked).toBe(source);
    }
  });
});

// WP03B-1: Heading 5 and 6 join the Heading menu through the same command,
// with the same safety, state and history as levels 1–4.
describe('WP03B-1 A: Heading 5 and Heading 6', () => {
  it('apply to text as one Undo step, rendering as h5 and h6', () => {
    for (const level of [5, 6]) {
      const e = caretIn('Intro\n\nPlain words\n\nEnd', 'words', 2);
      expect(setHeading(e.view, level)).toBe(true);
      const marks = '#'.repeat(level);
      expect(e.text()).toBe(`Intro\n\n${marks} Plain words\n\nEnd`);
      expect(html(e.text())).toBe(`<p>Intro</p>\n<h${level}>Plain words</h${level}>\n<p>End</p>\n`);
      expect(e.states()).toMatchObject({ heading: level, headingMixed: false, headingLevels: [level] });
      // The caret stays on the same text.
      expect(e.ranges()).toEqual([[pos(e.text(), 'words', 2), pos(e.text(), 'words', 2)]]);
      expect(e.depth()).toBe(1);
      e.undo();
      expect(e.text()).toBe('Intro\n\nPlain words\n\nEnd');
      expect(e.depth()).toBe(0);
      e.redo();
      expect(e.text()).toBe(`Intro\n\n${marks} Plain words\n\nEnd`);
    }
  });

  it('convert between every pair of levels 1–6, keeping text, closing marks and other lines', () => {
    for (let from = 1; from <= 6; from += 1) {
      for (let to = 1; to <= 6; to += 1) {
        if (from === to) continue;
        const doc = `para  \n\n${'#'.repeat(from)}   Title  text ##\n\ntail\t`;
        const e = caretIn(doc, 'Title', 1);
        setHeading(e.view, to);
        const expected = `para  \n\n${'#'.repeat(to)}   Title  text ##\n\ntail\t`;
        expect(e.text(), `${from}->${to}`).toBe(expected);
        expect(html(e.text()), `${from}->${to}`).toContain(`<h${to}>Title  text</h${to}>`);
        expect(e.states().heading).toBe(to);
        expect(e.depth()).toBe(1);
      }
    }
  });

  it('the same level, or Paragraph, makes Heading 5 and 6 text again', () => {
    for (const level of [5, 6]) {
      const same = caretIn(`${'#'.repeat(level)} Deep ${'#'.repeat(level)}`, 'Deep');
      setHeading(same.view, level);
      expect(same.text()).toBe('Deep');
      expect(same.states()).toMatchObject({ heading: 0, headingMixed: false });
      const paragraph = caretIn(`${'#'.repeat(level)} Deep`, 'Deep', 2);
      setHeading(paragraph.view, 0);
      expect(paragraph.text()).toBe('Deep');
      expect(paragraph.ranges()).toEqual([[2, 2]]);
      expect(html(paragraph.text())).toBe('<p>Deep</p>\n');
    }
  });

  it('mixed selections show each level and take the level chosen, then come off together', () => {
    const doc = '##### Five\n## Two\n###### Six\nText';
    const e = blocks(doc, [[0, doc.length]]);
    expect(e.states()).toMatchObject({ heading: null, headingMixed: true, headingLevels: [0, 2, 5, 6] });
    setHeading(e.view, 5);
    expect(e.text()).toBe('##### Five\n##### Two\n##### Six\n##### Text');
    expect(e.states()).toMatchObject({ heading: 5, headingMixed: false });
    setHeading(e.view, 5);
    expect(e.text()).toBe('Five\nTwo\nSix\nText');
    expect(e.depth()).toBe(2);
    e.undo();
    expect(e.text()).toBe('##### Five\n##### Two\n##### Six\n##### Text');
  });

  it('several selections change together, keeping direction and the primary selection', () => {
    const doc = '# One\n\nBody\n\n##### Five';
    const one = pos(doc, 'One');
    const five = pos(doc, 'Five');
    const e = blocks(doc, [[one + 3, one], [five, five + 2]], 1);
    setHeading(e.view, 6);
    const next = e.text();
    expect(next).toBe('###### One\n\nBody\n\n###### Five');
    expect(e.ranges()).toEqual([[pos(next, 'One') + 3, pos(next, 'One')], [pos(next, 'Five'), pos(next, 'Five') + 2]]);
    expect(e.main()).toBe(1);
    expect(e.depth()).toBe(1);
    // A backward selection over text keeps its direction.
    const backward = blocks('Chapter notes', [[7, 0]]);
    setHeading(backward.view, 5);
    expect(backward.text()).toBe('##### Chapter notes');
    expect(backward.ranges()).toEqual([[13, 6]]);
  });

  it('heading-like text in code, HTML, escapes or seven hashes is no Heading 5 or 6', () => {
    for (const [doc, needle] of [
      ['```\n##### not\n```', 'not'],
      ['    ###### code', 'code'],
      ['<div>\n##### x\n</div>', 'x'],
    ]) {
      const e = caretIn(doc, needle);
      expect(e.states().heading, doc).toBeNull();
      for (const level of [0, 5, 6]) expectDeclined(e, () => setHeading(e.view, level));
    }
    // Escaped and seven-hash lines are text: a heading is made in front.
    for (const doc of ['\\##### literal', '####### seven']) {
      const e = caretIn(doc, doc.slice(-3));
      expect(e.states().heading, doc).toBe(0);
      setHeading(e.view, 5);
      expect(e.text()).toBe(`##### ${doc}`);
      expect(html(e.text())).toBe(`<h5>${doc.replace('\\#', '#')}</h5>\n`);
    }
  });

  it('a selection reaching code or a Setext heading is declined whole, for levels 5 and 6', () => {
    const doc = 'Text\n\n```\ncode\n```';
    for (const level of [5, 6]) {
      const e = blocks(doc, [[1, 1], [pos(doc, 'code'), pos(doc, 'code')]]);
      expectDeclined(e, () => setHeading(e.view, level));
      const setext = caretIn('Title\n===', 'Title');
      expectDeclined(setext, () => setHeading(setext.view, level));
    }
  });

  it('caret help reads Heading 5 and 6 as the menu does, and the help names levels 1–6', () => {
    for (const level of [5, 6]) {
      const doc = `${'#'.repeat(level)} Deep`;
      const e = caretIn(doc, 'Deep', 2);
      expect(caretHelpContext(e.view.state)).toEqual({ topic: 'heading', detail: `Level ${level}` });
      expect(e.states().heading).toBe(level);
    }
    expect(MARKDOWN_HELP.heading.description).toContain('(levels 1–6)');
  });
});

// WP03B-1: the note's headings, read from the parse, for Go to heading.
const headingsOf = (doc) => documentHeadings(EditorState.create({ doc, extensions: [markdown({ base: markdownLanguage })] }));
const rendered = (doc) => count(html(doc), /<h[1-6]>/g);

describe('WP03B-1 B: the heading inventory', () => {
  it('lists ATX 1–6 and Setext headings in order, with level, line, text and caret target', () => {
    const doc = '# Top\n\nIntro\n\nSetext one\n===\n\n## Two ##\n\nSetext two\n---\n\n### Three\n#### Four\n##### Five\n###### Six';
    const { headings, omitted, complete } = headingsOf(doc);
    expect(omitted).toBe(0);
    expect(complete).toBe(true);
    expect(headings.map(({ level, line, text }) => [level, line, text])).toEqual([
      [1, 1, 'Top'], [1, 5, 'Setext one'], [2, 8, 'Two'], [2, 10, 'Setext two'],
      [3, 13, 'Three'], [4, 14, 'Four'], [5, 15, 'Five'], [6, 16, 'Six'],
    ]);
    expect(headings.map(({ anchor }) => doc.slice(anchor, anchor + 3))).toEqual(['Top', 'Set', 'Two', 'Set', 'Thr', 'Fou', 'Fiv', 'Six']);
    expect(headings).toHaveLength(rendered(doc));
    // Ascending positions: document order.
    expect(headings.map(({ from }) => from)).toEqual([...headings.map(({ from }) => from)].sort((a, b) => a - b));
  });

  it('keeps duplicates apart by position, and lists headings at the very start and end', () => {
    const doc = '## Notes\n\ntext\n\n## Notes\n\n## Notes';
    const { headings } = headingsOf(doc);
    expect(headings.map(({ text }) => text)).toEqual(['Notes', 'Notes', 'Notes']);
    expect(new Set(headings.map(({ from }) => from)).size).toBe(3);
    expect(headings[0].from).toBe(0);
    expect(headings[2].to).toBe(doc.length);
  });

  it('never lists heading-like text in code, HTML or escapes', () => {
    const doc = '# Real\n\n```md\n# fenced\n## fenced two\n```\n\n~~~\n### tilde\n~~~\n\n    #### indented\n\n\\# escaped\n\n#hashtag\n\n####### seven\n\n## Last';
    const { headings } = headingsOf(doc);
    expect(headings.map(({ text }) => text)).toEqual(['Real', 'Last']);
    expect(headings).toHaveLength(rendered(doc));
  });

  it('lists headings in quotes and list items, without their containers’ marks', () => {
    const doc = '> ## Quoted\n\n> Setext\n> quoted\n> ===\n\n- ### In item\n\n- Item text\n  ---';
    const { headings } = headingsOf(doc);
    expect(headings.map(({ level, text }) => [level, text])).toEqual([[2, 'Quoted'], [1, 'Setext quoted'], [3, 'In item'], [2, 'Item text']]);
    expect(headings).toHaveLength(rendered(doc));
  });

  it('keeps unusual headings: empty, inline Markdown, closing-only and long ones', () => {
    const long = 'Long '.repeat(60).trim();
    const doc = `#\n\n## **Bold** and \`code\`\n\n### ###\n\n#### ${long}`;
    const { headings } = headingsOf(doc);
    expect(headings.map(({ text }) => text)).toEqual(['', '**Bold** and `code`', '', long]);
    // An empty heading's caret target is still on its line.
    expect(doc.slice(headings[0].anchor - 1, headings[0].anchor)).toBe('#');
    expect(headings).toHaveLength(rendered(doc));
  });

  it('lists nothing from the first raw-HTML-like block on, nor the block just above it', () => {
    expect(headingsOf('# Before\n\n<!-- note -->\n\n# After')).toEqual({ headings: [expect.objectContaining({ text: 'Before' })], omitted: 1, complete: false });
    // No blank line between: the heading above may join it, so it is left out too.
    expect(headingsOf('# Before\n<div>\n\n# After')).toEqual({ headings: [], omitted: 2, complete: false });
    // The renderer shows HTML as text: a fence opened after it hides the heading the parse finds.
    expect(html('<div>\n```\n\n# After')).not.toContain('<h1>');
    expect(headingsOf('<div>\n```\n\n# After')).toEqual({ headings: [], omitted: 1, complete: false });
    expect(headingsOf('No headings here.\n\nAt all.')).toEqual({ headings: [], omitted: 0, complete: true });
    expect(headingsOf('')).toEqual({ headings: [], omitted: 0, complete: true });
  });
});

describe('WP03B-1 C: the inventory follows the current source', () => {
  const texts = (e) => documentHeadings(e.view.state).headings.map(({ level, text, line }) => `${level}:${text}@${line}`);
  it('after adding, changing, renaming, removing, Undo, Redo, moving lines and replacing the source', () => {
    const e = blocks('# One\n\nBody\n\n## Two', [[0, 0]]);
    expect(texts(e)).toEqual(['1:One@1', '2:Two@5']);
    // Adding: a new heading line.
    e.view.dispatch({ changes: { from: 5, insert: '\n\n### Added' } });
    expect(texts(e)).toEqual(['1:One@1', '3:Added@3', '2:Two@7']);
    // Changing a level through the command.
    e.view.dispatch({ selection: EditorSelection.single(pos(e.text(), 'Added')) });
    setHeading(e.view, 5);
    expect(texts(e)).toEqual(['1:One@1', '5:Added@3', '2:Two@7']);
    // Renaming.
    const added = pos(e.text(), 'Added');
    e.view.dispatch({ changes: { from: added, to: added + 5, insert: 'Renamed' } });
    expect(texts(e)).toEqual(['1:One@1', '5:Renamed@3', '2:Two@7']);
    // Removing.
    e.view.dispatch({ selection: EditorSelection.single(pos(e.text(), 'Two')) });
    setHeading(e.view, 0);
    expect(texts(e)).toEqual(['1:One@1', '5:Renamed@3']);
    // Undo and Redo.
    e.undo();
    expect(texts(e)).toEqual(['1:One@1', '5:Renamed@3', '2:Two@7']);
    e.redo();
    expect(texts(e)).toEqual(['1:One@1', '5:Renamed@3']);
    e.undo();
    // Moving the first heading's line down (CodeMirror's own command).
    e.view.dispatch({ selection: EditorSelection.single(1) });
    moveLineDown(e.view);
    expect(e.text().startsWith('\n# One')).toBe(true);
    expect(texts(e)).toEqual(['1:One@2', '5:Renamed@3', '2:Two@7']);
    // Replacing the source: a new state reads its own headings only.
    const replaced = blocks('###### Fresh\n\ntext');
    expect(texts(replaced)).toEqual(['6:Fresh@1']);
  });
});

describe('WP03B-1 D: going to a heading moves only the caret', () => {
  it('goes to each listed heading, duplicates included, without changing the source or history', () => {
    const doc = '# Notes\n\nalpha\n\n## Notes\n\nbeta\n\n## Notes';
    const e = blocks(doc, [[pos(doc, 'beta'), pos(doc, 'beta')]]);
    // An earlier edit to undo afterwards.
    e.view.dispatch({ changes: { from: e.text().length, insert: ' end' }, userEvent: 'input.type' });
    const edited = e.text();
    const depth = e.depth();
    const before = e.view.state;
    const { headings } = documentHeadings(before);
    expect(headings).toHaveLength(3);
    for (const heading of headings) {
      expect(goToHeading(e.view, heading, before.doc)).toBe(true);
      expect(e.ranges()).toEqual([[heading.anchor, heading.anchor]]);
      expect(e.text()).toBe(edited);
      expect(e.view.state.doc).toBe(before.doc);
      expect(e.depth()).toBe(depth);
      expect(redoDepth(e.view.state)).toBe(0);
    }
    // Each listed heading is its own: the second and third `Notes` differ.
    expect(headings[1].anchor).not.toBe(headings[2].anchor);
    expect(e.dispatched.at(-1)).toMatchObject({ userEvent: 'select.heading' });
    // Undo still takes back the earlier edit, in one step.
    e.undo();
    expect(e.text()).toBe(doc);
    expect(e.depth()).toBe(0);
  });

  it('a heading listed from another document goes nowhere', () => {
    const e = blocks('# One\n\n## Two');
    const listed = e.view.state.doc;
    const { headings } = documentHeadings(e.view.state);
    e.view.dispatch({ changes: { from: 0, insert: 'x\n\n' } });
    const now = e.view.state;
    expect(goToHeading(e.view, headings[1], listed)).toBe(false);
    expect(e.view.state).toBe(now);
    expect(goToHeading(e.view, null, now.doc)).toBe(false);
  });
});

describe('WP03B-1 E: Go to Line reads its entry as CodeMirror does', () => {
  const forty = Array.from({ length: 40 }, (_, i) => `line ${i + 1}`).join('\n');
  const target = (text, doc = forty, caret = 0) => gotoLineTarget(
    EditorState.create({ doc, selection: EditorSelection.single(caret) }),
    text,
  );
  it('takes line numbers, columns, offsets and percentages, one-based', () => {
    expect(target('12')).toEqual({ line: 12, target: 12, lines: 40, column: 0, pos: forty.indexOf('line 12'), clamped: false });
    expect(target(' 12 ')).toMatchObject({ line: 12, target: 12 });
    expect(target('1')).toMatchObject({ target: 1, clamped: false });
    expect(target('40')).toMatchObject({ target: 40, clamped: false });
    expect(target('12:4')).toMatchObject({ target: 12, column: 4 });
    expect(target('50%')).toMatchObject({ target: 20 });
    const doc = Array.from({ length: 40 }, () => 'x').join('\n');
    // From line 11: +2 and -1.
    expect(target('+2', doc, 20)).toMatchObject({ target: 13 });
    expect(target('-1', doc, 20)).toMatchObject({ target: 10 });
    expect(target(':3', doc, 20)).toMatchObject({ target: 11, column: 3 });
  });

  it('keeps an out-of-range line to the note’s first or last line, saying it was clamped', () => {
    expect(target('999')).toEqual({ line: 999, target: 40, lines: 40, column: 0, pos: forty.indexOf('line 40'), clamped: true });
    expect(target('0')).toMatchObject({ line: 0, target: 1, clamped: true });
    expect(target('-5')).toMatchObject({ target: 1, clamped: true });
    expect(target('3', 'single line')).toMatchObject({ target: 1, lines: 1, clamped: true });
  });

  it('reads empty or unreadable text as no line', () => {
    for (const text of ['', '   ', '+', '-', '%', 'abc', '12a', '1.5', '12:', '1 2', null, undefined]) {
      expect(target(text), String(text)).toBeNull();
    }
  });
});

// WP03B-1-F1 A: an inventory with uncertain Markdown boundaries is never a
// complete one, whether or not the parse found headings past them.
describe('WP03B-1-F1 A: incomplete heading inventories', () => {
  it('the reported note: a heading the renderer shows, inside HTML the parse cannot see past', () => {
    const doc = '<div>\n# Real title\n</div>';
    expect(html(doc)).toContain('<h1>Real title</h1>');
    expect(headingsOf(doc)).toEqual({ headings: [], omitted: 0, complete: false });
  });

  it('tells apart complete, complete-and-empty, incomplete with safe headings, and incomplete-and-empty', () => {
    // A: complete with headings.
    expect(headingsOf('# One\n\ntext\n\n## Two')).toMatchObject({ complete: true, omitted: 0, headings: [{ text: 'One' }, { text: 'Two' }] });
    // B: complete with none.
    expect(headingsOf('Just text.\n\nMore text.')).toEqual({ headings: [], omitted: 0, complete: true });
    // C: a safe heading before a separated HTML-like region with no heading nodes.
    const safe = '# Safe\n\ntext\n\n<section>\nplain\n</section>';
    expect(headingsOf(safe)).toEqual({ headings: [expect.objectContaining({ text: 'Safe', line: 1 })], omitted: 0, complete: false });
    // C: recognized headings after the region are left out, and counted.
    const after = '# Safe\n\n<!-- c -->\n\n## Later\n\n### Later still';
    expect(headingsOf(after)).toMatchObject({ headings: [{ text: 'Safe' }], omitted: 2, complete: false });
    // D: an HTML-like region with no recognized heading nodes, nothing safe before it.
    expect(headingsOf('<p>\nplain\n</p>')).toEqual({ headings: [], omitted: 0, complete: false });
    // D: an HTML-like region followed by recognized headings.
    expect(headingsOf('<br>\n\n# After\n\n## After two')).toEqual({ headings: [], omitted: 2, complete: false });
  });

  it('is complete or not by the source alone once the parse is available', () => {
    const late = EditorState.create({ doc: '# Late\n\n<div>\n# Hidden\n</div>', extensions: [markdown({ base: markdownLanguage })] });
    ensureSyntaxTree(late, late.doc.length, 5000);
    expect(documentHeadings(late)).toMatchObject({ headings: [{ text: 'Late' }], complete: false });
    const plain = EditorState.create({ doc: '# Late', extensions: [markdown({ base: markdownLanguage })] });
    ensureSyntaxTree(plain, plain.doc.length, 5000);
    expect(documentHeadings(plain)).toMatchObject({ headings: [{ text: 'Late' }], complete: true });
  });
});

// WP03B-1-F1 C: Go to Line's place is read from one state, the current one.
describe('WP03B-1-F1 C: Go to Line reads one state for the check and the place', () => {
  const twenty = Array.from({ length: 20 }, (_, i) => `row ${i + 1}`).join('\n');
  const at = (doc, line) => EditorState.create({ doc, selection: EditorSelection.single(EditorState.create({ doc }).doc.line(line).from) });
  const lineOf = (state, found) => state.doc.lineAt(found.pos).number;
  it('relative offsets follow the caret of the state given, clamped to its lines', () => {
    const from18 = at(twenty, 18);
    const plus5 = gotoLineTarget(from18, '+5');
    expect(plus5).toMatchObject({ line: 23, target: 20, clamped: true });
    expect(lineOf(from18, plus5)).toBe(20);
    expect(plus5.pos).toBe(from18.doc.line(20).from);
    // The same entry from line 2 is line 7: never mixed with another caret.
    expect(lineOf(at(twenty, 2), gotoLineTarget(at(twenty, 2), '+5'))).toBe(7);
    expect(lineOf(from18, gotoLineTarget(from18, '-4'))).toBe(14);
    expect(lineOf(from18, gotoLineTarget(from18, '3'))).toBe(3);
    expect(gotoLineTarget(from18, '-30')).toMatchObject({ target: 1, pos: 0, clamped: true });
  });

  it('percentages and absolute lines follow the document given', () => {
    const forty = Array.from({ length: 40 }, () => 'x').join('\n');
    expect(gotoLineTarget(at(twenty, 1), '50%')).toMatchObject({ target: 10 });
    expect(gotoLineTarget(at(forty, 1), '50%')).toMatchObject({ target: 20, pos: 38 });
    // Shortened to one line: every entry stays inside it.
    const one = at('one', 1);
    for (const text of ['20', '+5', '-5', '50%', '100%', '20:9', '1:99']) {
      const found = gotoLineTarget(one, text);
      expect(found.target, text).toBe(1);
      expect(found.pos, text).toBeGreaterThanOrEqual(0);
      expect(found.pos, text).toBeLessThanOrEqual(one.doc.length);
    }
    // Empty: the one place there is.
    const empty = at('', 1);
    for (const text of ['1', '20', '+3', '1:4', '50%']) expect(gotoLineTarget(empty, text), text).toMatchObject({ target: 1, pos: 0, lines: 1 });
  });

  it('columns keep to the line, never into the next', () => {
    const doc = 'abc\nlonger line\n';
    const state = at(doc, 1);
    expect(gotoLineTarget(state, '1:0').pos).toBe(0);
    expect(gotoLineTarget(state, '1:3').pos).toBe(3);
    expect(gotoLineTarget(state, '1:99').pos).toBe(3);
    expect(gotoLineTarget(state, '2:6').pos).toBe(4 + 6);
    expect(gotoLineTarget(state, '2:99').pos).toBe(4 + 'longer line'.length);
    expect(gotoLineTarget(state, '3:5')).toMatchObject({ target: 3, pos: doc.length });
  });
});

// WP03B-1-F2 C: an Enter during an IME composition is the composition's.
describe('WP03B-1-F2 C: Go to Line leaves a composing Enter to the input method', () => {
  it("reads a composing Enter as the composition's, in each form browsers give it", () => {
    expect(gotoLineEnterOwner({ key: 'Enter', keyCode: 13, isComposing: true })).toBe('composition');
    // The key code alone, as CodeMirror's form reads it.
    expect(gotoLineEnterOwner({ key: 'Process', keyCode: 13, isComposing: true })).toBe('composition');
    // Key code 229: the input method took the key, composing flag or not.
    expect(gotoLineEnterOwner({ key: 'Enter', keyCode: 229, isComposing: false })).toBe('composition');
    expect(gotoLineEnterOwner({ key: 'Enter', keyCode: 229, isComposing: true })).toBe('composition');
  });
  it("reads an ordinary Enter as the panel's and any other key as no one's", () => {
    expect(gotoLineEnterOwner({ key: 'Enter', keyCode: 13, isComposing: false })).toBe('panel');
    expect(gotoLineEnterOwner({ key: 'Enter', isComposing: false })).toBe('panel');
    expect(gotoLineEnterOwner({ key: 'Escape', keyCode: 27, isComposing: true })).toBeNull();
    expect(gotoLineEnterOwner({ key: 'Process', keyCode: 229, isComposing: true })).toBeNull();
    expect(gotoLineEnterOwner({ key: 'a', keyCode: 65, isComposing: false })).toBeNull();
    expect(gotoLineEnterOwner(null)).toBeNull();
  });
});

// WP03B-1-F3: a composing Enter's hold is the form's that took it.
describe("WP03B-1-F3: a composing Enter holds only its own Go to Line form's submission", () => {
  // A task queue run by hand: each scheduled end runs when the test says.
  const clock = () => {
    const tasks = new Map();
    let next = 1;
    return {
      schedule(fn) { const id = next++; tasks.set(id, fn); return id; },
      cancel(id) { tasks.delete(id); },
      run(id) { const fn = tasks.get(id); tasks.delete(id); fn?.(); },
      runAll() { for (const id of [...tasks.keys()]) this.run(id); },
      get pending() { return [...tasks.keys()]; },
    };
  };
  const form = (name) => ({ name });

  it('holds the form that took the Enter and no other, a replacement form included', () => {
    const c = clock();
    const holds = gotoLineCompositionHolds(c);
    const old = form('old');
    const replacement = form('replacement');
    holds.hold(old);
    expect(holds.holds(old)).toBe(true);
    expect(holds.holds(replacement)).toBe(false);
    expect(holds.holds(null)).toBe(false);
  });

  it("ends a hold with its task, and an ordinary submission follows", () => {
    const c = clock();
    const holds = gotoLineCompositionHolds(c);
    const f = form('f');
    holds.hold(f);
    c.runAll();
    expect(holds.holds(f)).toBe(false);
    expect(c.pending).toEqual([]);
  });

  it('releases a form when it closes, resets or is replaced; its end then does nothing', () => {
    const c = clock();
    const holds = gotoLineCompositionHolds(c);
    const old = form('old');
    holds.hold(old);
    holds.release(old);
    expect(holds.holds(old)).toBe(false);
    expect(c.pending).toEqual([]);
    // Releasing all (reset, destroy) leaves nothing scheduled or held.
    const a = form('a');
    const b = form('b');
    holds.hold(a);
    holds.hold(b);
    holds.releaseAll();
    expect(holds.holds(a) || holds.holds(b)).toBe(false);
    expect(c.pending).toEqual([]);
    // A release of a form never held is harmless.
    expect(() => holds.release(form('never'))).not.toThrow();
  });

  it("never lets an older form's delayed end cancel a newer form's hold", () => {
    const c = clock();
    const holds = gotoLineCompositionHolds(c);
    const old = form('old');
    const replacement = form('replacement');
    holds.hold(old);
    const [oldEnd] = c.pending;
    holds.hold(replacement);
    const [, newEnd] = c.pending;
    c.run(oldEnd);
    expect(holds.holds(old)).toBe(false);
    expect(holds.holds(replacement)).toBe(true);
    c.run(newEnd);
    expect(holds.holds(replacement)).toBe(false);
  });

  it('keeps one hold per form across repeated composing Enters; a stale end cannot cut a renewed one short', () => {
    const c = clock();
    const holds = gotoLineCompositionHolds(c);
    const f = form('f');
    holds.hold(f);
    const [first] = c.pending;
    holds.hold(f);
    holds.hold(f);
    // The earlier ends were cancelled; only the latest stands.
    expect(c.pending).toHaveLength(1);
    expect(c.pending[0]).not.toBe(first);
    // Even if a cancelled end ran, it would not end the renewed hold.
    c.run(first);
    expect(holds.holds(f)).toBe(true);
    c.runAll();
    expect(holds.holds(f)).toBe(false);
  });

  it('uses the real task queue by default, the hold ending after the current task', async () => {
    const holds = gotoLineCompositionHolds();
    const f = form('f');
    holds.hold(f);
    await Promise.resolve();
    expect(holds.holds(f)).toBe(true);
    await new Promise((resolve) => setTimeout(resolve));
    expect(holds.holds(f)).toBe(false);
  });
});

// WP03B-1-F2 F: a closed panel's reveal stops where it is.
describe("WP03B-1-F2 F: a Go to Line reveal's scroll is its panel's to settle", () => {
  class Region extends EventTarget {
    constructor() {
      super();
      this.scrollTop = 0;
      this.calls = [];
    }
    scrollTo(options) {
      this.calls.push(options);
      this.scrollTop = options.top;
    }
  }
  const fire = (target, type, init = {}) => {
    const event = new Event(type);
    if (init.target) Object.defineProperty(event, 'target', { value: init.target });
    target.dispatchEvent(event);
  };

  it('settles an active smooth reveal where it has reached, once', () => {
    const region = new Region();
    const reveal = createRevealScroll();
    reveal.begin(region, { smooth: true });
    expect(reveal.active).toBe(true);
    region.scrollTop = 177;
    expect(reveal.settle()).toBe(true);
    expect(region.calls).toEqual([{ top: 177, behavior: 'instant' }]);
    expect(reveal.active).toBe(false);
    // Nothing left to settle: no second scroll.
    expect(reveal.settle()).toBe(false);
    expect(region.calls).toHaveLength(1);
  });
  it('keeps nothing for an instant (reduced-motion) reveal, or none at all', () => {
    const region = new Region();
    const reveal = createRevealScroll();
    reveal.begin(region, { smooth: false });
    expect(reveal.active).toBe(false);
    expect(reveal.settle()).toBe(false);
    expect(region.calls).toEqual([]);
    expect(createRevealScroll().settle()).toBe(false);
  });
  it('lets a reveal that has ended, or that the writer took over, run on', () => {
    for (const type of ['scrollend', 'wheel', 'touchstart']) {
      const region = new Region();
      const reveal = createRevealScroll();
      reveal.begin(region, { smooth: true });
      fire(region, type);
      expect(reveal.active, type).toBe(false);
      expect(reveal.settle(), type).toBe(false);
      expect(region.calls, type).toEqual([]);
    }
  });
  it('ends at a press on the scroll region itself (its scrollbar), not on a control inside it', () => {
    const region = new Region();
    const reveal = createRevealScroll();
    reveal.begin(region, { smooth: true });
    fire(region, 'pointerdown', { target: {} });
    expect(reveal.active).toBe(true);
    fire(region, 'pointerdown', { target: region });
    expect(reveal.active).toBe(false);
  });
  it('gives way to a newer scroll: a newer reveal is the one settled, another scroll none', () => {
    const older = new Region();
    const newer = new Region();
    const reveal = createRevealScroll();
    reveal.begin(older, { smooth: true });
    reveal.begin(newer, { smooth: true });
    // The older region's events no longer reach the reveal.
    fire(older, 'scrollend');
    expect(reveal.active).toBe(true);
    newer.scrollTop = 40;
    expect(reveal.settle()).toBe(true);
    expect(older.calls).toEqual([]);
    expect(newer.calls).toEqual([{ top: 40, behavior: 'instant' }]);
    // The source's own scroll (not the panel's) replaces the reveal: nothing to stop.
    reveal.begin(newer, { smooth: true });
    reveal.begin(newer, { smooth: false });
    expect(reveal.settle()).toBe(false);
    expect(newer.calls).toHaveLength(1);
  });
  it('lets the reveal go after its time, and releases without scrolling', () => {
    vi.useFakeTimers();
    try {
      const region = new Region();
      const reveal = createRevealScroll({ timeout: 500 });
      reveal.begin(region, { smooth: true });
      vi.advanceTimersByTime(499);
      expect(reveal.active).toBe(true);
      vi.advanceTimersByTime(1);
      expect(reveal.active).toBe(false);
      reveal.begin(region, { smooth: true });
      reveal.release();
      expect(reveal.active).toBe(false);
      expect(reveal.settle()).toBe(false);
      expect(region.calls).toEqual([]);
    } finally {
      vi.useRealTimers();
    }
  });
});

// ── WP03B-2: table creation and structural editing ──
//
// Every edit is read from Markdown's parse, checked against CreatorCrate's
// renderer reading of the same table, and made as one Undo step; a refusal
// changes nothing at all (the very same state: source, selections, history).
const renderedTables = (source) => [...html(source).matchAll(/<table>([\s\S]*?)<\/table>/g)]
  .map(([, body]) => [...body.matchAll(/<tr>([\s\S]*?)<\/tr>/g)]
    .map(([, row]) => [...row.matchAll(/<t[hd]>([\s\S]*?)<\/t[hd]>/g)].map(([, cell]) => cell)));
const lines = (...rows) => rows.join('\n');
const markIn = (source, marked) => {
  expect(source.split(marked.replace('⟨', '')).length, marked).toBe(2);
  return source.replace(marked.replace('⟨', ''), marked);
};
// The edit succeeds as one Undo step to exactly `result`, with one caret in
// the document; Undo restores the source exactly and Redo the result.
function expectEdit(e, run, result) {
  const source = e.text();
  const depth = e.depth();
  expect(run(e.view)).toEqual({ ok: true });
  expect(e.text()).toBe(result);
  expect(e.depth()).toBe(depth + 1);
  const caret = e.view.state.selection.main;
  expect(caret.empty).toBe(true);
  expect(caret.head).toBeLessThanOrEqual(e.text().length);
  const at = caret.head;
  e.undo();
  expect(e.text()).toBe(source);
  e.redo();
  expect(e.text()).toBe(result);
  e.view.dispatch({ selection: EditorSelection.cursor(at) });
}
// The edit is refused: the very same state, and a reason.
function expectRefused(e, run, reason) {
  const before = e.view.state;
  const result = run(e.view);
  expect(result.ok).toBe(false);
  if (reason) expect(result.reason).toMatch(reason);
  expect(e.view.state).toBe(before);
}
// Types at the caret, as the user would after an edit.
const typeAt = (e, text) => e.view.dispatch({
  changes: { from: e.view.state.selection.main.head, insert: text },
  selection: { anchor: e.view.state.selection.main.head + text.length },
  userEvent: 'input.type',
});
const rowAbove = (view) => insertTableRow(view, 'above');
const rowBelow = (view) => insertTableRow(view, 'below');
const columnLeft = (view) => insertTableColumn(view, 'left');
const columnRight = (view) => insertTableColumn(view, 'right');

const T = lines('Before', '', '| A | B |', '| :-- | --: |', '| 1 | 2 |', '| 3 | 4 |', '| 5 | 6 |', '', 'After');

describe('WP03B-2: table creation dimensions', () => {
  it('reads a size only as a whole number within its limit, never clamping', () => {
    expect(TABLE_LIMITS).toEqual({ columns: 10, rows: 20 });
    for (const [value, number] of [['1', 1], [' 3 ', 3], ['10', 10], [10, 10], ['07', 7]]) {
      expect(tableDimension(value, 10), String(value)).toBe(number);
    }
    for (const value of ['', ' ', '0', '-1', '1.5', '2.0', '1e1', 'abc', '11', 11, 0, -2, 2.5, NaN, Infinity, null, undefined, '3 4', '+3']) {
      expect(tableDimension(value, 10), String(value)).toBeNull();
    }
    expect(tableDimension('20', TABLE_LIMITS.rows)).toBe(20);
    expect(tableDimension('21', TABLE_LIMITS.rows)).toBeNull();
  });

  it('inserts the smallest, a typical and the largest table, each rendered as asked, as one Undo', () => {
    for (const [columns, rows] of [[1, 1], [3, 2], [TABLE_LIMITS.columns, TABLE_LIMITS.rows]]) {
      const e = editor('Intro⟨');
      expect(insertTable(e.view, String(columns), String(rows))).toEqual({ ok: true });
      const tables = renderedTables(e.text());
      expect(tables).toHaveLength(1);
      expect(tables[0]).toHaveLength(rows + 1);
      expect(tables[0].every((row) => row.length === columns)).toBe(true);
      expect(tables[0][0]).toEqual(Array.from({ length: columns }, (_, index) => `Column ${index + 1}`));
      expect(tables[0].slice(1).flat().every((cell) => cell === '')).toBe(true);
      expect(e.text().split('\n')).toHaveLength(2 + 2 + rows);
      expect(e.selected()).toBe('Column 1');
      expect(e.depth()).toBe(1);
      const result = e.text();
      e.undo();
      expect(e.text()).toBe('Intro');
      e.redo();
      expect(e.text()).toBe(result);
    }
    const one = editor('Intro⟨');
    insertTable(one.view, 1, 1);
    expect(one.text()).toBe(lines('Intro', '', '| Column 1 |', '| -------- |', '|          |'));
  });

  it('refuses an invalid or oversized size, changing nothing', () => {
    for (const [columns, rows] of [[0, 2], [11, 2], [3, 0], [3, 21], ['1.5', 2], [3, '2.5'], ['', 2], [-1, 2], ['abc', 2], [3, '1e1'], [1000000, 1000000]]) {
      const e = editor('Intro⟨');
      expectRefused(e, (view) => insertTable(view, columns, rows), /1–10 columns and 1–20 rows/);
      expect(e.depth()).toBe(0);
    }
  });

  it('keeps the blocks around it: a blank line, a heading, a paragraph, a table', () => {
    const table = lines('| Column 1 | Column 2 |', '| -------- | -------- |', '|          |          |');
    const cases = [
      // A blank line between blocks is taken.
      ['Intro\n⟨\nOutro', lines('Intro', '', table, '', 'Outro')],
      ['⟨\nOutro', lines(table, '', 'Outro')],
      // After a heading (ATX or Setext), whole.
      ['# Title⟨\nText', lines('# Title', '', table, '', 'Text')],
      ['Ti⟨tle\n=====\nText', lines('Title', '=====', '', table, '', 'Text')],
      // After the whole paragraph, never between its lines (WP03B-2-F1).
      ['one⟨\ntwo', lines('one', 'two', '', table)],
      ['one⟨', lines('one', '', table)],
      // In a table: after the whole table, never splitting it.
      [lines('| ⟨A |', '| - |', '| 1 |', 'tail'), lines('| A |', '| - |', '| 1 |', 'tail', '', table)],
      [lines('| ⟨A |', '| - |', '| 1 |', '', 'Next'), lines('| A |', '| - |', '| 1 |', '', table, '', 'Next')],
    ];
    for (const [marked, result] of cases) {
      const e = editor(marked);
      expect(insertTable(e.view, 2, 1), marked).toEqual({ ok: true });
      expect(e.text(), marked).toBe(result);
      e.undo();
      expect(e.text()).toBe(marked.replace('⟨', ''));
    }
    // The other blocks render as before.
    const whole = editor('one⟨\ntwo');
    insertTable(whole.view, 2, 1);
    expect(html(whole.text())).toMatch(/^<p>one<br \/>\ntwo<\/p>\n<table>[\s\S]*<\/table>\n$/);
    const heading = editor('Ti⟨tle\n=====\nText');
    insertTable(heading.view, 2, 1);
    expect(html(heading.text())).toMatch(/^<h1>Title<\/h1>\n<table>[\s\S]*<\/table>\n<p>Text<\/p>\n$/);
  });

  it('refuses inside lists, quotes, code, raw HTML and with several cursors', () => {
    for (const marked of [
      '- item⟨\n- next',
      '- item\n⟨\n- next',
      '> quote⟨',
      '```\ncode⟨\n```',
      '```\n⟨\n```',
      '    indented⟨',
      '<div>\n\ntext⟨',
      'para\n<div>⟨</div>',
    ]) {
      const e = editor(marked);
      expectRefused(e, (view) => insertTable(view, 2, 1), /not inside a list, quote, code or raw HTML/);
    }
    const several = multi('one\n\ntwo', [[0, 0], [5, 5]]);
    const before = several.view.state;
    expect(insertTable(several.view, 2, 1).ok).toBe(false);
    expect(several.view.state).toBe(before);
  });
});

describe('WP03B-2: recognizing tables and the cell at the cursor', () => {
  it('offers each edit only where it can apply', () => {
    const at = (marked) => tableEditStates(editor(marked).view.state);
    const header = at(markIn(T, '| ⟨A |'));
    expect(header.ok).toBe(true);
    expect(header.edits).toMatchObject({ rowBelow: true, columnLeft: true, columnRight: true, deleteColumn: true });
    expect(header.edits.rowAbove).toMatch(/below the header/);
    expect(header.edits.deleteRow).toMatch(/header and delimiter rows stay/);
    const delimiter = at(markIn(T, '| :⟨-- |'));
    expect(delimiter.edits.rowAbove).toMatch(/below the header/);
    expect(delimiter.edits.deleteRow).toMatch(/header and delimiter rows stay/);
    expect(delimiter.edits.rowBelow).toBe(true);
    const body = at(markIn(T, '| ⟨3 |'));
    expect(Object.values(body.edits).every((state) => state === true)).toBe(true);
    expect(TABLE_EDITS).toEqual(['rowAbove', 'rowBelow', 'deleteRow', 'columnLeft', 'columnRight', 'deleteColumn']);
    // Outside a table: the line before, the blank line after, between two tables.
    for (const marked of [markIn(T, 'Before⟨'), T.replace('6 |\n\n', '6 |\n⟨\n'),
      lines('| A |', '| - |', '| 1 |', '⟨', '| B |', '| - |', '| 2 |')]) {
      const states = at(marked);
      expect(states.ok, marked).toBe(false);
      expect(states.reason).toMatch(/Place the cursor in a table/);
      expect(Object.values(states.edits).every((state) => typeof state === 'string')).toBe(true);
    }
  });

  it('places a caret on a pipe in the cell that pipe ends, and after it in the cell it starts', () => {
    const table = lines('| A | B | C |', '| - | - | - |', '| 1 | 2 | 3 |');
    const header = (source) => renderedTables(source)[0][0];
    const leftOf = (marked) => {
      const e = editor(marked);
      expect(columnLeft(e.view)).toEqual({ ok: true });
      return header(e.text());
    };
    // At the leading pipe (and before it): the first column.
    expect(leftOf(`⟨${table}`)).toEqual(['', 'A', 'B', 'C']);
    // Before the second pipe: the first column; after it: the second.
    expect(leftOf(table.replace('| A |', '| A ⟨|'))).toEqual(['', 'A', 'B', 'C']);
    expect(leftOf(table.replace('| A | B', '| A |⟨ B'))).toEqual(['A', '', 'B', 'C']);
    // After the trailing pipe: the last column.
    expect(leftOf(table.replace('| C |', '| C |⟨'))).toEqual(['A', 'B', '', 'C']);
    // An empty cell is a cell like any other.
    const empty = editor(lines('|  | B |', '| - | - |', '| ⟨ | 2 |'));
    expect(columnRight(empty.view)).toEqual({ ok: true });
    expect(empty.text()).toBe(lines('|  |   | B |', '| - | --- | - |', '|  |   | 2 |'));
  });

  it('takes a selection within one cell, in either direction; refuses one across cells or rows', () => {
    const e = editor(T);
    const three = T.indexOf('| 3 |');
    e.view.dispatch({ selection: EditorSelection.single(three + 3, three + 1) });
    expect(e.selected()).toBe(' 3');
    expect(deleteTableRow(e.view)).toEqual({ ok: true });
    expect(e.text()).toBe(T.replace('| 3 | 4 |\n', ''));
    for (const [from, to] of [[three + 2, three + 6], [T.indexOf('| 1'), three + 2]]) {
      for (const [anchor, head] of [[from, to], [to, from]]) {
        const s = editor(T);
        s.view.dispatch({ selection: EditorSelection.single(anchor, head) });
        for (const edit of TABLE_EDITS) expectRefused(s, (view) => editTable(view, edit), /one cell/);
      }
    }
  });

  it('refuses several cursors untouched: selections, directions and primary all kept', () => {
    const one = T.indexOf('| 1 |') + 2;
    const three = T.indexOf('| 3 |') + 2;
    let state = EditorState.create({
      doc: T,
      selection: EditorSelection.create([EditorSelection.cursor(one), EditorSelection.range(three + 1, three)], 1),
      extensions: [history(), markdown({ base: markdownLanguage }), EditorState.allowMultipleSelections.of(true)],
    });
    const view = { get state() { return state; }, dispatch(spec) { state = state.update(spec).state; }, focus() {} };
    const before = state;
    for (const edit of TABLE_EDITS) {
      const result = editTable(view, edit);
      expect(result).toEqual({ ok: false, reason: expect.stringMatching(/one cursor/) });
      expect(state).toBe(before);
    }
    expect(tableEditStates(state).ok).toBe(false);
    expect(state.selection.mainIndex).toBe(1);
    expect(state.selection.main.anchor).toBe(three + 1);
    expect(undoDepth(state)).toBe(0);
  });

  it('refuses tables the parse and the renderer could read apart, or that are not reliably bounded', () => {
    const refused = [
      // A row with more cells than the header (the renderer drops them).
      lines('| A | B |', '| - | - |', '| ⟨1 | 2 | 3 |'),
      // A code span's pipe splits the cell for both: here that makes three.
      lines('A | B', '--- | ---', '⟨`a|b` | 2'),
      // Header and delimiter rows with different outer pipes.
      lines('| A | B |', '--- | ---', '| ⟨1 | 2 |'),
      // `\\|`: the renderer reads the pipe as escaped, the parse as a cell boundary.
      lines('| A | B |', '| - | - |', '| ⟨a \\\\| b |'),
      // A row indented four spaces (the renderer's indented code).
      lines('| A | B |', '|---|---|', '| ⟨1 | 2 |', '    | 3 | 4 |'),
      // Raw HTML directly after (the renderer, without HTML, continues the table).
      lines('| A | B |', '|---|---|', '| ⟨1 | 2 |', '<div>'),
      // Raw HTML before it leaves the renderer's blocks uncertain (WP03A-F1).
      lines('<div>', '', '| A | B |', '|---|---|', '| ⟨1 | 2 |'),
      // In a quote or a list.
      lines('> | A | B |', '> | - | - |', '> | ⟨1 | 2 |'),
      lines('- | A | B |', '  | - | - |', '  | ⟨1 | 2 |'),
      // A tab before a row.
      lines('| A | B |', '| - | - |', '\t| ⟨1 | 2 |'),
    ];
    for (const marked of refused) {
      const states = tableEditStates(editor(marked).view.state);
      expect(states.ok, marked).toBe(false);
      for (const edit of TABLE_EDITS) expectRefused(editor(marked), (view) => editTable(view, edit));
    }
    // Table-like text in code is not a table.
    expect(tableEditStates(editor('```\n| a | b |\n| - | - |\n| ⟨1 | 2 |\n```').view.state).reason).toMatch(/Place the cursor in a table/);
    // Raw HTML after a blank line leaves the table as it is.
    expect(tableEditStates(editor(lines('| A | B |', '|---|---|', '| ⟨1 | 2 |', '', '<div>')).view.state).ok).toBe(true);
  });
});

describe('WP03B-2: rows', () => {
  const blank = '|   |   |';
  it('inserts a row above or below the first, middle and last data row', () => {
    const cases = [
      ['| ⟨1 |', rowAbove, T.replace('| 1 | 2 |', `${blank}\n| 1 | 2 |`)],
      ['| ⟨3 |', rowAbove, T.replace('| 3 | 4 |', `${blank}\n| 3 | 4 |`)],
      ['| ⟨5 |', rowAbove, T.replace('| 5 | 6 |', `${blank}\n| 5 | 6 |`)],
      ['| ⟨1 |', rowBelow, T.replace('| 1 | 2 |', `| 1 | 2 |\n${blank}`)],
      ['| 3 | ⟨4 |', rowBelow, T.replace('| 3 | 4 |', `| 3 | 4 |\n${blank}`)],
      ['| 5 | 6 |⟨', rowBelow, T.replace('| 5 | 6 |', `| 5 | 6 |\n${blank}`)],
      // From the header or the delimiter row: first in the body.
      ['| ⟨A |', rowBelow, T.replace('| 1 | 2 |', `${blank}\n| 1 | 2 |`)],
      ['| --⟨: |', rowBelow, T.replace('| 1 | 2 |', `${blank}\n| 1 | 2 |`)],
    ];
    for (const [marked, run, result] of cases) {
      const e = editor(markIn(T, marked));
      expectEdit(e, run, result);
      // The header, its alignments and the blocks around stay; one row more.
      expect(e.text()).toContain('| A | B |\n| :-- | --: |\n');
      expect(renderedTables(e.text())[0]).toHaveLength(5);
      expect(html(e.text())).toMatch(/^<p>Before<\/p>\n<table>[\s\S]*<\/table>\n<p>After<\/p>\n$/);
      // The caret is in the new row's first cell.
      typeAt(e, 'x');
      expect(e.text()).toBe(result.replace(blank, '| x  |   |'));
    }
  });

  it('never inserts a row above the header or between it and its delimiter', () => {
    for (const marked of ['| ⟨A |', '⟨| A |', '| :-⟨- |']) {
      expectRefused(editor(markIn(T, marked)), rowAbove, /below the header/);
    }
  });

  it('deletes the first, middle and last data row; the caret keeps its column', () => {
    const cases = [
      ['| ⟨1 |', T.replace('| 1 | 2 |\n', ''), '| 3 | 4 |', 2],
      ['| 3 | ⟨4 |', T.replace('| 3 | 4 |\n', ''), '| 5 | 6 |', 6],
      // The last row: the caret goes to the row before.
      ['| 5 | ⟨6 |', T.replace('\n| 5 | 6 |', ''), '| 3 | 4 |', 6],
    ];
    for (const [marked, result, row, offset] of cases) {
      const e = editor(markIn(T, marked));
      expectEdit(e, deleteTableRow, result);
      expect(e.view.state.selection.main.head).toBe(result.indexOf(row) + offset);
      expect(renderedTables(e.text())[0]).toHaveLength(3);
      expect(e.text()).toContain('| A | B |\n| :-- | --: |\n');
    }
  });

  it('never deletes the header or delimiter row', () => {
    for (const marked of ['| ⟨A |', '| B |⟨', '| ⟨:-- |']) {
      expectRefused(editor(markIn(T, marked)), deleteTableRow, /header and delimiter rows stay/);
    }
  });

  it('may delete the last data row: a header and delimiter alone still render as a table', () => {
    const source = lines('Intro', '', '| A | B |', '| :-: | --- |', '| ⟨1 | 2 |');
    const e = editor(source);
    const result = lines('Intro', '', '| A | B |', '| :-: | --- |');
    expectEdit(e, deleteTableRow, result);
    expect(html(result)).toBe('<p>Intro</p>\n<table>\n<thead>\n<tr>\n<th>A</th>\n<th>B</th>\n</tr>\n</thead>\n</table>\n');
    // The caret goes to the header, same column.
    expect(e.view.state.selection.main.head).toBe(result.indexOf('A |'));
    // Then no row is left to delete, and rows can come back.
    expectRefused(e, deleteTableRow, /header and delimiter rows stay/);
    expectEdit(e, rowBelow, `${result}\n|   |   |`);
  });

  it('keeps escaped pipes, code spans, formatting and empty cells, and renders them as before', () => {
    const source = lines('| A | B |', '| - | - |', '| x \\| y | `c\\|d` |', '| **b** | [l](https://e.x) |', '|  | ⟨ |');
    const e = editor(source);
    const result = `${source.replace('⟨', '')}\n|   |   |`;
    expectEdit(e, rowBelow, result);
    expect(renderedTables(result)[0]).toEqual([
      ['A', 'B'], ['x | y', '<code>c|d</code>'], ['<strong>b</strong>', '<a href="https://e.x">l</a>'], ['', ''], ['', ''],
    ]);
    const plain = source.replace('⟨', '');
    const del = editor(plain.replace('| x \\| y', '| x \\| ⟨y'));
    expectEdit(del, deleteTableRow, plain.replace('| x \\| y | `c\\|d` |\n', ''));
  });

  it('stops at the row limit; an existing larger table may still lose rows, never be cut down', () => {
    const table = (rows) => lines('| A |', '| - |', ...Array.from({ length: rows }, (_, index) => `| r${index + 1} |`));
    const full = table(TABLE_LIMITS.rows).replace('| r5 |', '| ⟨r5 |');
    for (const run of [rowAbove, rowBelow]) expectRefused(editor(full), run, /at most 20 data rows/);
    expect(tableEditStates(editor(full).view.state).edits).toMatchObject({ deleteRow: true, columnLeft: true });
    const larger = editor(table(25).replace('| r5 |', '| ⟨r5 |'));
    expectRefused(larger, rowBelow, /at most 20 data rows/);
    expectEdit(larger, deleteTableRow, table(25).replace('| r5 |\n', ''));
    expect(renderedTables(larger.text())[0]).toHaveLength(25);
    // One under the limit: one more row, then no more.
    const almost = editor(table(TABLE_LIMITS.rows - 1).replace('| r5 |', '| ⟨r5 |'));
    expect(rowBelow(almost.view)).toEqual({ ok: true });
    expectRefused(almost, rowBelow, /at most 20 data rows/);
  });

  it('keeps headings, lists, quotes and code next to the table, and other tables, exactly', () => {
    const around = lines('# Heading', '| A | B |', '| - | - |', '| ⟨1 | 2 |', '> quote', '', '| C | D |', '| - | - |', '| 3 | 4 |', '- item', '', '```', '| x |', '```');
    const plain = around.replace('⟨', '');
    const e = editor(around);
    const result = plain.replace('| 1 | 2 |', '| 1 | 2 |\n|   |   |');
    expectEdit(e, rowBelow, result);
    expect(html(result)).toMatch(/^<h1>Heading<\/h1>\n<table>[\s\S]*<\/table>\n<blockquote>\n<p>quote<\/p>\n<\/blockquote>\n<table>[\s\S]*<\/table>\n<ul>\n<li>item<\/li>\n<\/ul>\n<pre><code>\| x \|\n<\/code><\/pre>\n$/);
    expect(renderedTables(result).map((table) => table.length)).toEqual([3, 2]);
    // The second table, edited alone.
    const second = editor(plain.replace('| 3 |', '| ⟨3 |'));
    expectEdit(second, deleteTableColumn, plain.replace('| C | D |\n| - | - |\n| 3 | 4 |', '| D |\n| - |\n| 4 |'));
    expect(renderedTables(second.text())).toEqual([[['A', 'B'], ['1', '2']], [['D'], ['4']]]);
  });
});

describe('WP03B-2: columns', () => {
  it('inserts a column left or right of the first, middle and last column, keeping alignments', () => {
    const table = lines('| A | B | C |', '| :-- | :-: | --: |', '| 1 | 2 | 3 |', '| 4 | 5 | 6 |');
    const cases = [
      ['| ⟨1', columnLeft, lines('|   | A | B | C |', '| --- | :-- | :-: | --: |', '|   | 1 | 2 | 3 |', '|   | 4 | 5 | 6 |')],
      ['| ⟨A', columnRight, lines('| A |   | B | C |', '| :-- | --- | :-: | --: |', '| 1 |   | 2 | 3 |', '| 4 |   | 5 | 6 |')],
      ['| ⟨5', columnLeft, lines('| A |   | B | C |', '| :-- | --- | :-: | --: |', '| 1 |   | 2 | 3 |', '| 4 |   | 5 | 6 |')],
      ['| ⟨B', columnRight, lines('| A | B |   | C |', '| :-- | :-: | --- | --: |', '| 1 | 2 |   | 3 |', '| 4 | 5 |   | 6 |')],
      ['| ⟨6', columnLeft, lines('| A | B |   | C |', '| :-- | :-: | --- | --: |', '| 1 | 2 |   | 3 |', '| 4 | 5 |   | 6 |')],
      ['| --⟨: |', columnRight, lines('| A | B | C |   |', '| :-- | :-: | --: | --- |', '| 1 | 2 | 3 |   |', '| 4 | 5 | 6 |   |')],
    ];
    for (const [marked, run, result] of cases) {
      const e = editor(markIn(table, marked));
      expectEdit(e, run, result);
      const shown = renderedTables(result)[0];
      expect(shown.every((row) => row.length === 4)).toBe(true);
      expect(shown.flat().filter(Boolean)).toEqual(['A', 'B', 'C', '1', '2', '3', '4', '5', '6']);
    }
    // The caret goes into the new column, in the same row (the header from the delimiter row).
    const body = editor(markIn(table, '| ⟨5'));
    columnLeft(body.view);
    typeAt(body, 'x');
    expect(body.text()).toContain('| 4 | x  | 5 | 6 |');
    const delimiter = editor(markIn(table, '| --⟨: |'));
    columnRight(delimiter.view);
    typeAt(delimiter, 'D');
    expect(delimiter.text().split('\n')[0]).toBe('| A | B | C | D  |');
  });

  it('inserts a column in a table without outer pipes, adding the pipe a new outer cell needs', () => {
    const bare = lines('A | B', '--- | :-:', '⟨1 | 2');
    const left = editor(bare);
    expectEdit(left, columnLeft, lines('|   | A | B', '| --- | --- | :-:', '|   | 1 | 2'));
    expect(renderedTables(left.text())[0]).toEqual([['', 'A', 'B'], ['', '1', '2']]);
    const right = editor(bare.replace('⟨1 | 2', '1 | ⟨2'));
    expectEdit(right, columnRight, lines('A | B |   |', '--- | :-: | --- |', '1 | 2 |   |'));
    expect(renderedTables(right.text())[0]).toEqual([['A', 'B', ''], ['1', '2', '']]);
  });

  it('leaves a short row short where the new column lies past its cells', () => {
    const short = lines('| A | ⟨B |', '| - | - |', '| 1 |', '2');
    const e = editor(short);
    expectEdit(e, columnRight, lines('| A | B |   |', '| - | - | --- |', '| 1 |', '2'));
    expect(renderedTables(e.text())[0]).toEqual([['A', 'B', ''], ['1', '', ''], ['2', '', '']]);
    const first = editor(short.replace('⟨', '').replace('| A', '| ⟨A'));
    expectEdit(first, columnLeft, lines('|   | A | B |', '| --- | - | - |', '|   | 1 |', '|   | 2'));
    expect(renderedTables(first.text())[0]).toEqual([['', 'A', 'B'], ['', '1', ''], ['', '2', '']]);
  });

  it('keeps escaped pipes, code spans and formatting in every cell', () => {
    const source = lines('| A | B |', '| :-: | - |', '| x \\| y | `c\\|d` |', '| **b** | ⟨*i* |');
    const e = editor(source);
    expectEdit(e, columnLeft, lines('| A |   | B |', '| :-: | --- | - |', '| x \\| y |   | `c\\|d` |', '| **b** |   | *i* |'));
    expect(renderedTables(e.text())[0]).toEqual([
      ['A', '', 'B'], ['x | y', '', '<code>c|d</code>'], ['<strong>b</strong>', '', '<em>i</em>'],
    ]);
  });

  it('stops at the column limit; an existing wider table may still lose columns', () => {
    const wide = (count) => lines(
      `| ${Array.from({ length: count }, (_, index) => `H${index}`).join(' | ')} |`,
      `|${' --- |'.repeat(count)}`,
      `| ${Array.from({ length: count }, (_, index) => `c${index}`).join(' | ')} |`,
    );
    const full = editor(wide(TABLE_LIMITS.columns).replace('| c3', '| ⟨c3'));
    for (const run of [columnLeft, columnRight]) expectRefused(full, run, /at most 10 columns/);
    const wider = editor(wide(12).replace('| c3', '| ⟨c3'));
    expectRefused(wider, columnRight, /at most 10 columns/);
    expect(deleteTableColumn(wider.view)).toEqual({ ok: true });
    expect(renderedTables(wider.text())[0][0]).toHaveLength(11);
    expect(wider.text()).not.toContain('H3');
  });

  it('deletes the first, middle and last column with their delimiter cells, keeping the other alignments', () => {
    const table = lines('| A | B | C |', '| :-- | :-: | --: |', '| 1 | 2 | 3 |');
    const cases = [
      // [caret, result, row the caret stays in, text the caret is at]
      ['| ⟨A', lines('| B | C |', '| :-: | --: |', '| 2 | 3 |'), 0, 'B'],
      ['| ⟨2', lines('| A | C |', '| :-- | --: |', '| 1 | 3 |'), 2, '3'],
      ['| C |⟨', lines('| A | B |', '| :-- | :-: |', '| 1 | 2 |'), 0, 'B'],
    ];
    for (const [marked, result, row, at] of cases) {
      const e = editor(markIn(table, marked));
      expectEdit(e, deleteTableColumn, result);
      const line = result.split('\n')[row];
      expect(e.view.state.selection.main.head).toBe(result.indexOf(line) + line.indexOf(at));
      expect(renderedTables(result)[0].every((cells) => cells.length === 2)).toBe(true);
    }
  });

  it('deletes a column of a table without outer pipes, and from short rows', () => {
    const bare = editor(lines('A | B | C', '--- | :-: | ---', '1 | ⟨2 | 3'));
    expectEdit(bare, deleteTableColumn, lines('A | C', '--- | ---', '1 | 3'));
    const last = editor(lines('A | B | C', '--- | :-: | ---', '1 | 2 | ⟨3'));
    expectEdit(last, deleteTableColumn, lines('A | B', '--- | :-:', '1 | 2'));
    expect(renderedTables(last.text())[0]).toEqual([['A', 'B'], ['1', '2']]);
    const short = editor(lines('| ⟨A | B |', '| - | - |', '| 1 |', '| 2', '3 |'));
    expectEdit(short, deleteTableColumn, lines('| B |', '| - |', '| |', '|', '|'));
    expect(renderedTables(short.text())[0]).toEqual([['B'], [''], [''], ['']]);
  });

  it('never deletes the last column, nor leaves a table without the pipes it needs', () => {
    expectRefused(editor(lines('| ⟨A |', '| - |', '| 1 |')), deleteTableColumn, /last column cannot be deleted/);
    expect(tableEditStates(editor(lines('| ⟨A |', '| - |')).view.state).edits.deleteColumn).toMatch(/last column/);
    // Two columns without outer pipes: the one left gains both (WP03B-2-F1).
    expectEdit(editor(lines('A | ⟨B', '--- | ---', '1 | 2')), deleteTableColumn, lines('|A |', '|--- |', '|1 |'));
    // A one-cell row with no pipe could only become a blank line.
    expectRefused(editor(lines('| ⟨A | B |', '| - | - |', 'solo')), deleteTableColumn, /too complex/);
    // A first cell without a leading pipe goes with the spaces after its
    // pipe: a three-space indent stays three (four would start code).
    const indented = editor(lines('   ⟨A | B | C', '   --- | :-: | ---', '   1 | 2 | 3'));
    expectEdit(indented, deleteTableColumn, lines('   B | C', '   :-: | ---', '   2 | 3'));
    expect(renderedTables(indented.text())[0]).toEqual([['B', 'C'], ['2', '3']]);
  });
});

describe('WP03B-2: history around table edits', () => {
  it('keeps earlier history: one Undo takes back only the table edit', () => {
    const e = editor(markIn(T, 'After⟨'));
    typeAt(e, '!');
    expect(e.depth()).toBe(1);
    e.view.dispatch({ selection: EditorSelection.cursor(e.text().indexOf('| 3') + 2) });
    expect(insertTableColumn(e.view, 'right')).toEqual({ ok: true });
    expect(deleteTableRow(e.view)).toEqual({ ok: true });
    expect(e.depth()).toBe(3);
    e.undo();
    e.undo();
    expect(e.text()).toBe(`${T}!`);
    e.undo();
    expect(e.text()).toBe(T);
    // A refusal adds nothing.
    const r = editor(markIn(T, '| ⟨A'));
    typeAt(r, 'z');
    expectRefused(r, deleteTableRow);
    expect(r.depth()).toBe(1);
  });

  it('keeps WP01 Add Row as Insert row below', () => {
    const a = editor(markIn(T, '| ⟨3'));
    const b = editor(markIn(T, '| ⟨3'));
    expect(addTableRow(a.view)).toEqual({ ok: true });
    expect(insertTableRow(b.view, 'below')).toEqual({ ok: true });
    expect(a.text()).toBe(b.text());
    expect(a.view.state.selection.main.head).toBe(b.view.state.selection.main.head);
  });
});

// ── WP03B-2-F1: targeted table corrections ──
const blockShapes = (source) => html(source).replace(/<table>[\s\S]*?<\/table>\n/g, '<table/>\n');

describe('WP03B-2-F1 A: a table goes after the whole paragraph', () => {
  const table = lines('| Column 1 |', '| -------- |', '|          |');
  // Inserted from `marked`: the paragraph's source, and its rendering, stay
  // exactly; only the table is added after it. One Undo step, exact Redo.
  function expectAfterParagraph(marked, result) {
    const e = editor(marked);
    const source = marked.replace('⟨', '');
    expect(insertTable(e.view, 1, 1), JSON.stringify(marked)).toEqual({ ok: true });
    expect(e.text(), JSON.stringify(marked)).toBe(result);
    expect(e.selected()).toBe('Column 1');
    expect(e.depth()).toBe(1);
    expect(renderedTables(result).at(-1)).toEqual([['Column 1'], ['']]);
    // Every block rendered before renders the same, in order; the table is
    // the one addition.
    expect(blockShapes(result).replace('<table/>\n', ''), JSON.stringify(marked)).toBe(blockShapes(source));
    expect(html(result).split('<table>').length - html(source).split('<table>').length).toBe(1);
    e.undo();
    expect(e.text()).toBe(source);
    expect(e.depth()).toBe(0);
    e.redo();
    expect(e.text()).toBe(result);
  }

  it('exact reproduction A1: a bold span across the caret’s line stays one bold paragraph', () => {
    expect('**Alpha⟨\nBeta**'.indexOf('⟨')).toBe(7);
    const result = lines('**Alpha', 'Beta**', '', table);
    expectAfterParagraph('**Alpha⟨\nBeta**', result);
    expect(html(result)).toMatch(/^<p><strong>Alpha<br \/>\nBeta<\/strong><\/p>\n<table>/);
    expect(html(result)).not.toContain('**');
  });

  it('exact reproduction A2: a hard break stays, and so does its paragraph', () => {
    const result = `Alpha  \nBeta\n\n${table}`;
    expectAfterParagraph('Alpha⟨  \nBeta', result);
    expectAfterParagraph('Alpha  ⟨\nBeta', result);
    expect(html(result)).toMatch(/^<p>Alpha<br \/>\nBeta<\/p>\n<table>/);
  });

  it('a soft-broken paragraph, from its first, middle and last line', () => {
    const result = lines('one', 'two', 'three', '', table);
    for (const marked of ['⟨one\ntwo\nthree', 'o⟨ne\ntwo\nthree', 'one\ntw⟨o\nthree', 'one\ntwo\nthree⟨']) {
      expectAfterParagraph(marked, result);
    }
    expect(html(result)).toMatch(/^<p>one<br \/>\ntwo<br \/>\nthree<\/p>\n<table>/);
  });

  it('inline spans across the caret’s line: italic, strikethrough, code, link', () => {
    for (const source of ['*one\ntwo*', '~~one\ntwo~~', '`one\ntwo`', '[one\ntwo](https://e.x)', 'a *b\nc* **d\ne**']) {
      expectAfterParagraph(source.replace('\n', '⟨\n'), `${source}\n\n${table}`);
    }
  });

  it('a paragraph followed by another block, with or without a blank line between', () => {
    expectAfterParagraph('**one⟨\ntwo**\n\n# Next', lines('**one', 'two**', '', table, '', '# Next'));
    expectAfterParagraph('**one⟨\ntwo**\n# Next', lines('**one', 'two**', '', table, '', '# Next'));
    expectAfterParagraph('one⟨\ntwo\n\n- item', lines('one', 'two', '', table, '', '- item'));
    expectAfterParagraph('one⟨\ntwo\n\nthree\nfour', lines('one', 'two', '', table, '', 'three', 'four'));
    expectAfterParagraph('# Head\none⟨\ntwo\n> q', lines('# Head', 'one', 'two', '', table, '', '> q'));
  });

  it('significant trailing spaces: every hard break, and the last line’s spaces, stay as written', () => {
    const source = 'one  \ntwo  \nthree  ';
    expectAfterParagraph('one  \ntw⟨o  \nthree  ', `${source}\n\n${table}`);
    expect(html(`${source}\n\n${table}`)).toMatch(/^<p>one<br \/>\ntwo<br \/>\nthree<\/p>\n<table>/);
    // A backslash hard break too.
    expectAfterParagraph('one\\\n⟨two', `one\\\ntwo\n\n${table}`);
  });

  it('keeps the accepted single-line, blank-line, heading, table and end placements', () => {
    expectAfterParagraph('Intro⟨', lines('Intro', '', table));
    expectAfterParagraph('⟨', table);
    expectAfterParagraph('Intro\n⟨\nOutro', lines('Intro', '', table, '', 'Outro'));
    expectAfterParagraph('one⟨\n\ntwo', lines('one', '', table, '', 'two'));
    expectAfterParagraph('# Ti⟨tle\nText', lines('# Title', '', table, '', 'Text'));
    expectAfterParagraph(lines('| ⟨A |', '| - |', '| 1 |'), lines('| A |', '| - |', '| 1 |', '', table));
    // Still refused in lists, quotes, code and raw HTML.
    for (const marked of ['- **a⟨\n  b**', '> **a⟨\n> b**', '```\na⟨\nb\n```', 'para⟨\nmore\n<div>']) {
      expectRefused(editor(marked), (view) => insertTable(view, 1, 1), /not inside a list, quote, code or raw HTML/);
    }
  });
});

describe('WP03B-2-F1 B: an edit applies only to the cell the menu read', () => {
  const two = lines('| A | B |', '| --- | --- |', '| x | y |', '', '| C | D |', '| --- | --- |', '| z | q |');

  it('exact reproduction: Delete row read in the first table never deletes a row of the second', () => {
    expect(two.indexOf('z')).toBe(61);
    const e = editor(two);
    e.view.dispatch({ selection: EditorSelection.cursor(2) });
    const read = tableEditStates(e.view.state);
    expect(read.edits.deleteRow).toMatch(/header and delimiter rows stay/);
    expect(read.target).toEqual({ from: 0, rowIndex: 0, column: 0 });
    e.view.dispatch({ selection: EditorSelection.cursor(61) });
    // The current cell would allow it, but not the cell the menu read.
    expect(tableEditStates(e.view.state).edits.deleteRow).toBe(true);
    for (const edit of TABLE_EDITS) {
      expectRefused(e, (view) => editTable(view, edit, read.target), /changed since Edit table opened/);
    }
    expect(e.depth()).toBe(0);
    expect(e.text()).toBe(two);
  });

  it('another row, another column, outside the table, or a moved table: refused', () => {
    const base = editor(two);
    base.view.dispatch({ selection: EditorSelection.cursor(two.indexOf('x')) });
    const read = tableEditStates(base.view.state).target;
    expect(read).toEqual({ from: 0, rowIndex: 2, column: 0 });
    for (const pos of [two.indexOf('A'), two.indexOf('y'), two.indexOf('\n\n') + 1, two.length]) {
      const e = editor(two);
      e.view.dispatch({ selection: EditorSelection.cursor(pos) });
      for (const edit of TABLE_EDITS) expectRefused(e, (view) => editTable(view, edit, read));
    }
    // An edit above moves the table: the reading is of another document.
    const moved = editor(`Intro\n\n${two}`);
    moved.view.dispatch({ selection: EditorSelection.cursor(moved.text().indexOf('x')) });
    const before = tableEditStates(moved.view.state).target;
    moved.view.dispatch({ changes: { from: 0, insert: '!' }, selection: EditorSelection.cursor(moved.text().indexOf('x') + 1) });
    expectRefused(moved, (view) => editTable(view, 'deleteRow', before));
  });

  it('the very cell the menu read: the edit applies as before', () => {
    const e = editor(two);
    e.view.dispatch({ selection: EditorSelection.cursor(61) });
    const { target } = tableEditStates(e.view.state);
    expectEdit(e, (view) => editTable(view, 'deleteRow', target), two.replace('\n| z | q |', ''));
  });
});

describe('WP03B-2-F1 C: two columns without outer pipes become one framed column', () => {
  const bare = lines('A | B', ':--- | ---:', 'x | y');
  it('exact reproductions: delete A, delete B', () => {
    const a = editor(bare.replace('A |', '⟨A |'));
    expectEdit(a, deleteTableColumn, lines('| B|', '| ---:|', '| y|'));
    expect(renderedTables(a.text())).toEqual([[['B'], ['y']]]);
    expect(a.view.state.selection.main.head).toBe(a.text().indexOf('B'));
    const b = editor(bare.replace('| y', '| ⟨y'));
    expectEdit(b, deleteTableColumn, lines('|A |', '|:--- |', '|x |'));
    expect(renderedTables(b.text())).toEqual([[['A'], ['x']]]);
    expect(b.view.state.selection.main.head).toBe(b.text().indexOf('x'));
  });

  it('every alignment, cell spacing, indentation and one-sided pipes are kept', () => {
    const cases = [
      [lines('A | ⟨B', ':-: | ---', '1 | 2'), lines('|A |', '|:-: |', '|1 |'), [['A'], ['1']]],
      [lines('⟨A  |  B', '---|:-:', 'x|y'), lines('|  B|', '|:-:|', '|y|'), [['B'], ['y']]],
      [lines('  ⟨A | B', '  --- | ---', '  1 | 2'), lines('  | B|', '  | ---|', '  | 2|'), [['B'], ['2']]],
      // A leading pipe alone does not hold one cell for the parse: it gains a
      // trailing one. A trailing pipe alone already holds the cell left.
      [lines('| A | ⟨B', '| --- | ---:', '| 1 | 2'), lines('| A |', '| --- |', '| 1 |'), [['A'], ['1']]],
      [lines('| ⟨A | B', '| --- | ---:', '| 1 | 2'), lines('| B|', '| ---:|', '| 2|'), [['B'], ['2']]],
      [lines('⟨A | B |', '--- | ---: |', '1 | 2 |'), lines('B |', '---: |', '2 |'), [['B'], ['2']]],
      [lines('A | ⟨B |', ':-- | ---: |', '1 | 2 |'), lines('A |', ':-- |', '1 |'), [['A'], ['1']]],
    ];
    // The renderer's sanitizer drops alignment styles, so each delimiter
    // cell's marker is held in the exact source above.
    for (const [marked, result, shown] of cases) {
      const e = editor(marked);
      expectEdit(e, deleteTableColumn, result);
      expect(renderedTables(result), marked).toEqual([shown]);
    }
  });

  it('empty and short rows, and a header and delimiter alone', () => {
    // Short rows: `| y` (one cell, the first column's) and `x` are left whole
    // when the column deleted lies past their cells.
    const short = editor(lines('A | ⟨B', '--- | ---', ' | y', 'x'));
    expectEdit(short, deleteTableColumn, lines('|A |', '|--- |', ' | y', 'x'));
    expect(renderedTables(short.text())).toEqual([[['A'], ['y'], ['x']]]);
    // An empty surviving cell: `x |` keeps its pipe, and B's empty cell shows empty.
    const empty = editor(lines('⟨A | B', '--- | ---', 'x |'));
    expectEdit(empty, deleteTableColumn, lines('| B|', '| ---|', '|'));
    expect(renderedTables(empty.text())).toEqual([[['B'], ['']]]);
    const header = editor(lines('⟨A | B', '--- | :-:'));
    expectEdit(header, deleteTableColumn, lines('| B|', '| :-:|'));
    expect(renderedTables(header.text())).toEqual([[['B']]]);
    const headerB = editor(lines('A | ⟨B', '--- | :-:'));
    expectEdit(headerB, deleteTableColumn, lines('|A |', '|--- |'));
    expect(renderedTables(headerB.text())).toEqual([[['A']]]);
    // A short one-cell row without pipes, in the deleted column: still refused whole.
    expectRefused(editor(lines('⟨A | B', '--- | ---', 'x')), deleteTableColumn, /too complex/);
  });

  it('keeps framed two-to-one deletion, and never deletes the last column', () => {
    const framed = editor(lines('| ⟨A | B |', '| :-- | --: |', '| 1 | 2 |'));
    expectEdit(framed, deleteTableColumn, lines('| B |', '| --: |', '| 2 |'));
    const one = editor(lines('| B|', '| ---:|', '| ⟨y|'));
    expectRefused(one, deleteTableColumn, /last column cannot be deleted/);
  });
});

// ── WP03B-2-F2: an empty cell kept by a trailing pipe alone ──
describe('WP03B-2-F2 C: a trailing pipe alone with an empty kept cell gains a leading one', () => {
  const marked = lines('⟨A |   |', ':--- | ---: |', 'x | y |');

  it('exact reproduction: Delete column at offset 1 keeps the empty header, its delimiter and y', () => {
    const source = marked.replace('⟨', '');
    const e = editor(marked.replace('⟨', ''));
    e.view.dispatch({ selection: EditorSelection.cursor(1) });
    expect(tableEditStates(e.view.state).edits.deleteColumn).toBe(true);
    const result = lines('|   |', '| ---: |', '| y |');
    expectEdit(e, deleteTableColumn, result);
    // Exact surviving cells: the empty header's three spaces, `---:`, y.
    expect(result.split('\n')[0].slice(1, -1)).toBe('   ');
    expect(result.split('\n')[1].slice(1, -1)).toBe(' ---: ');
    // CreatorCrate's renderer: one column, an empty header, one data row.
    expect(renderedTables(result)).toEqual([[[''], ['y']]]);
    expect((html(result).match(/<th[\s>]/g) || []).length).toBe(1);
    expect((html(result).match(/<td[\s>]/g) || []).length).toBe(1);
    // The caret lies in a cell of the new table, which reads as one column.
    const after = tableEditStates(e.view.state);
    expect(after.ok).toBe(true);
    expect(after.edits.deleteColumn).toMatch(/last column cannot be deleted/);
    // One Undo step back to the exact original; Redo to the exact result.
    e.undo();
    expect(e.text()).toBe(source);
    expect(e.depth()).toBe(0);
    e.redo();
    expect(e.text()).toBe(result);
  });

  it('every other alignment marker on the delimiter kept', () => {
    for (const marker of ['---', ':---', ':---:', '-:']) {
      const e = editor(lines('⟨A |   |', `--- | ${marker} |`, 'x | y |'));
      const result = lines('|   |', `| ${marker} |`, '| y |');
      expectEdit(e, deleteTableColumn, result);
      expect(renderedTables(result), marker).toEqual([[[''], ['y']]]);
    }
    // Spacing of the kept cells is exact, too.
    const spaced = editor(lines('⟨A |  |', '---|:-:|', 'x|  y  |'));
    expectEdit(spaced, deleteTableColumn, lines('|  |', '|:-:|', '|  y  |'));
    expect(renderedTables(spaced.text())).toEqual([[[''], ['y']]]);
  });

  it('nonempty kept cells after a trailing pipe alone stay as they were', () => {
    const e = editor(lines('⟨A | B |', '--- | ---: |', '1 | 2 |'));
    expectEdit(e, deleteTableColumn, lines('B |', '---: |', '2 |'));
    expect(renderedTables(e.text())).toEqual([[['B'], ['2']]]);
  });

  it('a row can be inserted below in the table it leaves, as one more Undo step', () => {
    const e = editor(marked);
    expectEdit(e, deleteTableColumn, lines('|   |', '| ---: |', '| y |'));
    e.view.dispatch({ selection: EditorSelection.cursor(e.text().indexOf('y')) });
    expect(tableEditStates(e.view.state).edits.rowBelow).toBe(true);
    const grown = lines('|   |', '| ---: |', '| y |', '|   |');
    expectEdit(e, rowBelow, grown);
    expect(renderedTables(grown)).toEqual([[[''], ['y'], ['']]]);
    expect(e.depth()).toBe(2);
    e.undo();
    expect(e.text()).toBe(lines('|   |', '| ---: |', '| y |'));
    e.undo();
    expect(e.text()).toBe(marked.replace('⟨', ''));
  });

  it('bare and framed deletion and the last-column refusal are unchanged', () => {
    const bare = lines('A | B', ':--- | ---:', 'x | y');
    expectEdit(editor(bare.replace('A |', '⟨A |')), deleteTableColumn, lines('| B|', '| ---:|', '| y|'));
    expectEdit(editor(bare.replace('| y', '| ⟨y')), deleteTableColumn, lines('|A |', '|:--- |', '|x |'));
    expectEdit(editor(lines('| ⟨A |   |', '| :-- | --: |', '| 1 | 2 |')), deleteTableColumn, lines('|   |', '| --: |', '| 2 |'));
    expectRefused(editor(lines('|   |', '| ---: |', '| ⟨y |')), deleteTableColumn, /last column cannot be deleted/);
  });
});

describe('WP03B-2-F1 D: a header row’s indentation is its first column', () => {
  const at = (marked) => tableEditStates(editor(marked).view.state);
  it('exact reproduction: Insert column left from offset 2 of a three-space-indented header', () => {
    const source = lines('   | A | B |', '   | --- | --- |', '   | x | y |');
    const e = editor(source);
    e.view.dispatch({ selection: EditorSelection.cursor(2) });
    expect(tableAt(e.view.state)).not.toBeNull();
    expect(tableEditStates(e.view.state).target).toEqual({ from: 3, rowIndex: 0, column: 0 });
    expectEdit(e, columnLeft, lines('   |   | A | B |', '   | --- | --- | --- |', '   |   | x | y |'));
    // The same as from just before the leading pipe.
    const pipe = editor(source);
    pipe.view.dispatch({ selection: EditorSelection.cursor(3) });
    expectEdit(pipe, columnLeft, e.text());
  });

  it('zero to three spaces, every position of the header, delimiter and data indentation', () => {
    for (const spaces of [0, 1, 2, 3]) {
      const pad = ' '.repeat(spaces);
      const source = lines(`${pad}| A | B |`, `${pad}| --- | --- |`, `${pad}| x | y |`);
      const lineStarts = [0, source.indexOf('\n') + 1, source.lastIndexOf('\n') + 1];
      lineStarts.forEach((start, rowIndex) => {
        for (let offset = 0; offset <= spaces; offset += 1) {
          const e = editor(source);
          e.view.dispatch({ selection: EditorSelection.cursor(start + offset) });
          const label = `${spaces} spaces, row ${rowIndex}, +${offset}`;
          expect(tableAt(e.view.state), label).not.toBeNull();
          const states = tableEditStates(e.view.state);
          expect(states.ok, label).toBe(true);
          expect(states.target, label).toEqual({ from: spaces, rowIndex, column: 0 });
          expect(columnLeft(e.view), label).toEqual({ ok: true });
          expect(renderedTables(e.text())[0][0], label).toEqual(['', 'A', 'B']);
        }
      });
    }
  });

  it('never reaches past the header’s own line, nor into unsupported indentation', () => {
    const table = lines('   | A | B |', '   | --- | --- |', '   | x | y |');
    const outside = [
      `Intro⟨\n\n${table}`,
      `Intro\n⟨\n${table}`,
      `${table}\n⟨`,
      `${table}\n\n  ⟨ x`,
      // Another table, a blank line before.
      lines('| P |', '| - |', '| 1 |', '⟨', table),
    ];
    for (const marked of outside) {
      const states = at(marked);
      expect(states.ok, marked).toBe(false);
      expect(states.reason, marked).toMatch(/Place the cursor in a table/);
      expect(tableAt(editor(marked).view.state), marked).toBeNull();
    }
    // Adjacent tables: each header's indentation is its own table's.
    const adjacent = lines('  | P |', '  | - |', '  | 1 |', '', '  | Q |', '  | - |', '  | 2 |');
    const second = editor(adjacent);
    second.view.dispatch({ selection: EditorSelection.cursor(adjacent.indexOf('  | Q') + 1) });
    expect(tableEditStates(second.view.state).target).toEqual({ from: adjacent.indexOf('| Q'), rowIndex: 0, column: 0 });
    const first = editor(adjacent);
    first.view.dispatch({ selection: EditorSelection.cursor(1) });
    expect(tableEditStates(first.view.state).target).toEqual({ from: 2, rowIndex: 0, column: 0 });
    // Four spaces or a tab: indented code, never a table.
    for (const source of [lines('    | A | B |', '    | --- | --- |'), lines('\t| A | B |', '\t| --- | --- |')]) {
      for (const pos of [0, 1, 2]) {
        const e = editor(source);
        e.view.dispatch({ selection: EditorSelection.cursor(Math.min(pos, 1)) });
        expect(tableEditStates(e.view.state).ok, JSON.stringify([source, pos])).toBe(false);
        expect(tableAt(e.view.state)).toBeNull();
      }
    }
  });
});

describe('WP03B-2-F1 E: the Insert table help stays compact and complete', () => {
  it('says the sizes, their limits, where a table goes and Edit table, in one line’s words', () => {
    const { description } = MARKDOWN_HELP.table;
    expect(description).toBe('1–10 columns, 1–20 data rows; on a blank line or after a paragraph, heading or table. In a table, use Edit table.');
    expect(description.length).toBeLessThan(MARKDOWN_HELP.codeBlock.description.length + 5);
  });
});

// ── WP03B-3: Tab and Shift+Tab in tables and code ──

// An editor with several selections: `ranges` as [anchor, head] pairs.
function editorWith(doc, ranges, main = 0) {
  const e = editor(doc);
  e.view.dispatch({ selection: EditorSelection.create(ranges.map(([anchor, head]) => EditorSelection.range(anchor, head ?? anchor)), main) });
  return e;
}
// A position by line (1-based) and column.
const posAt = (doc, line, column) => doc.split('\n').slice(0, line - 1).reduce((sum, text) => sum + text.length + 1, 0) + column;
// The caret's line and column.
const caretOf = (e) => {
  const { head } = e.view.state.selection.main;
  const line = e.view.state.doc.lineAt(head);
  return [line.number, head - line.from];
};
// Every Tab (or Shift+Tab) move from the caret: the [line, column] reached,
// until one is not a move. The source and history never change on the way.
function walkCells(e, direction, limit = 40) {
  const source = e.text();
  const depth = e.depth();
  const reached = [];
  let end = 'limit';
  for (let step = 0; step < limit; step += 1) {
    const plan = tableNavigationTarget(e.view.state, direction);
    if (!plan || plan.kind !== 'move') {
      end = plan;
      break;
    }
    const before = e.view.state;
    expect(navigateTableCell(e.view, direction)).toEqual({ handled: true });
    expect(e.view.state.doc).toBe(before.doc);
    expect(e.view.state.selection.main.empty).toBe(true);
    expect(e.view.state.selection.ranges).toHaveLength(1);
    reached.push(caretOf(e));
  }
  expect(e.text()).toBe(source);
  expect(e.depth()).toBe(depth);
  return { reached, end };
}

const NAV = lines(
  'Intro',
  '',
  '| Name | Role | Note |',
  '| :--- | :---: | ---: |',
  '| Ada | **Lead** | a \\| b |',
  '|  | `x` |   |',
  '| Bo | *Dev* | |',
  '',
  'After | not | a table',
);

describe('WP03B-3 A: Tab and Shift+Tab move between a table’s source cells', () => {
  it('goes through the header, past the delimiter row, through every data cell in row order', () => {
    const e = editor(markIn(NAV, '| ⟨Name |'));
    const { reached, end } = walkCells(e, 1);
    expect(reached).toEqual([
      [3, 9], [3, 16],
      [5, 2], [5, 8], [5, 19],
      [6, 2], [6, 5], [6, 11],
      [7, 2], [7, 7], [7, 15],
    ]);
    // Each lands at its cell's text: escaped pipes and formatting are text.
    const doc = e.text();
    expect(doc.slice(posAt(doc, 5, 19), posAt(doc, 5, 25))).toBe('a \\| b');
    expect(doc.slice(posAt(doc, 5, 8), posAt(doc, 5, 16))).toBe('**Lead**');
    expect(doc.slice(posAt(doc, 6, 5), posAt(doc, 6, 8))).toBe('`x`');
    // From the last cell, Tab is Insert row below's.
    expect(end).toMatchObject({ kind: 'addRow' });
  });

  it('goes back the same way, to the last header cell from the first data cell, and stops at the first header cell', () => {
    const e = editor(markIn(NAV, '| Bo | *Dev* | ⟨|'));
    const { reached, end } = walkCells(e, -1);
    expect(reached).toEqual([
      [7, 7], [7, 2],
      [6, 11], [6, 5], [6, 2],
      [5, 19], [5, 8], [5, 2],
      [3, 16], [3, 9], [3, 2],
    ]);
    // Shift+Tab from the first header cell is not a table move: it never
    // wraps to the last cell and never adds a row.
    expect(end).toBeNull();
    expect(navigateTableCell(e.view, -1)).toEqual({ handled: false });
    expect(caretOf(e)).toEqual([3, 2]);
  });

  it('reads the cell from anywhere in it, as Edit table does: its text, its edges, its pipes and indentation', () => {
    const next = (marked) => {
      const e = editor(marked);
      navigateTableCell(e.view, 1);
      return caretOf(e);
    };
    // Beginning, middle and end of the cell's text, its padding.
    expect(next(markIn(NAV, '| ⟨Ada |'))).toEqual([5, 8]);
    expect(next(markIn(NAV, '| A⟨da |'))).toEqual([5, 8]);
    expect(next(markIn(NAV, '| Ada⟨ |'))).toEqual([5, 8]);
    expect(next(markIn(NAV, '| Ada ⟨|'))).toEqual([5, 8]);
    // After a pipe: the cell it starts.
    expect(next(markIn(NAV, '| Ada |⟨ **'))).toEqual([5, 19]);
    // The leading pipe and the line's start: the first cell.
    expect(next(markIn(NAV, '⟨| Ada'))).toEqual([5, 8]);
    // The trailing pipe: the last cell.
    expect(next(markIn(NAV, 'b |⟨'))).toEqual([6, 2]);
    // An empty cell.
    expect(next(markIn(NAV, '| ⟨ | `x`'))).toEqual([6, 5]);
    // An indented table: its rows' indentation is their first cell.
    const indented = lines('   | A | B |', '   | - | - |', '   | 1 | 2 |');
    expect(next(`⟨${indented}`)).toEqual([1, 9]);
    expect(next(indented.replace('   | 1', ' ⟨  | 1'))).toEqual([3, 9]);
    expect(next(indented.replace('| B |\n', '| B |⟨\n'))).toEqual([3, 5]);
  });

  it('moves from the delimiter row without touching it: forward to the first data cell, back to the last header cell', () => {
    for (const marked of [markIn(NAV, '| :-⟨-- |'), markIn(NAV, '⟨| :--- |'), markIn(NAV, ' ---: ⟨|')]) {
      const forward = editor(marked);
      expect(navigateTableCell(forward.view, 1)).toEqual({ handled: true });
      expect(caretOf(forward)).toEqual([5, 2]);
      expect(forward.text()).toBe(NAV);
      const back = editor(marked);
      expect(navigateTableCell(back.view, -1)).toEqual({ handled: true });
      expect(caretOf(back)).toEqual([3, 16]);
      expect(back.depth()).toBe(0);
    }
  });

  it('is not a table move outside a reliably read table: Tab keeps its own behavior there', () => {
    const outside = [
      markIn(NAV, 'Intro⟨'),
      NAV.replace('|\n\nAfter', '|\n⟨\nAfter'),
      // Pipe-separated text that is no table.
      markIn(NAV, 'After | n⟨ot'),
      // A row with more cells than the header: the renderer drops them, so
      // the table is not read at all (WP03B-2).
      lines('| A | B |', '| - | - |', '| 1 | 2 | ⟨3 |'),
      // Raw HTML before the table leaves its blocks uncertain (WP03A-F1).
      lines('<div>', '', '| A | B |', '| - | - |', '| ⟨1 | 2 |'),
      // A table in a quote is not a top-level table.
      lines('> | A | B |', '> | - | - |', '> | ⟨1 | 2 |'),
    ];
    for (const marked of outside) {
      const e = editor(marked);
      const before = e.view.state;
      expect(tableNavigationTarget(before, 1), marked).toBeNull();
      expect(navigateTableCell(e.view, 1), marked).toEqual({ handled: false });
      expect(navigateTableCell(e.view, -1), marked).toEqual({ handled: false });
      expect(e.view.state, marked).toBe(before);
    }
  });

  it('never leaves a table for another: each table is its own sequence', () => {
    const two = lines('| A | B |', '| - | - |', '| 1 | 2 |', '', '| C | D |', '| - | - |', '| 3 | 4 |');
    const first = editor(two.replace('| 2 |', '| ⟨2 |'));
    expect(tableNavigationTarget(first.view.state, 1)).toMatchObject({ kind: 'addRow' });
    expect(tableNavigationTarget(first.view.state, 1).target.table.from).toBe(0);
    const second = editor(two.replace('| C |', '| ⟨C |'));
    expect(tableNavigationTarget(second.view.state, -1)).toBeNull();
    walkCells(second, 1);
    expect(caretOf(second)).toEqual([7, 6]);
  });
});

describe('WP03B-3 B: selections and table moves', () => {
  it('moves a selection within one cell to a caret in the next cell, replacing nothing', () => {
    const from = NAV.indexOf('Ada');
    const e = editorWith(NAV, [[from + 3, from]]);
    expect(navigateTableCell(e.view, 1)).toEqual({ handled: true });
    expect(caretOf(e)).toEqual([5, 8]);
    expect(e.text()).toBe(NAV);
    expect(e.depth()).toBe(0);
  });

  it('leaves a selection across cells or rows, and several selections, to Tab’s own behavior', () => {
    const ada = NAV.indexOf('Ada');
    const lead = NAV.indexOf('**Lead**');
    const bo = NAV.indexOf('Bo');
    for (const ranges of [[[ada, lead + 2]], [[lead + 2, ada]], [[ada, bo]], [[ada], [bo]], [[ada], [ada + 2]]]) {
      const e = editorWith(NAV, ranges);
      const before = e.view.state;
      expect(tableNavigationTarget(before, 1), JSON.stringify(ranges)).toBeNull();
      expect(navigateTableCell(e.view, 1)).toEqual({ handled: false });
      expect(e.view.state).toBe(before);
    }
  });
});

describe('WP03B-3 C: a short row’s missing cells are never visited or written', () => {
  const RAGGED = lines('| A | B | C |', '| - | - | - |', '| 1 | 2', '| 3 |', '| 4 | 5 | 6 |');

  it('visits only the cells each row has, in document order', () => {
    const e = editor(`⟨${RAGGED}`);
    const { reached, end } = walkCells(e, 1);
    expect(reached).toEqual([[1, 6], [1, 10], [3, 2], [3, 6], [4, 2], [5, 2], [5, 6], [5, 10]]);
    expect(end).toMatchObject({ kind: 'addRow' });
    expect(e.text()).toBe(RAGGED);
    const back = walkCells(e, -1);
    expect(back.reached).toEqual([[5, 6], [5, 2], [4, 2], [3, 6], [3, 2], [1, 10], [1, 6], [1, 2]]);
    expect(e.text()).toBe(RAGGED);
    // The renderer still reads every row's missing cells as empty ones.
    expect(renderedTables(e.text())[0].map((row) => row.length)).toEqual([3, 3, 3, 3]);
  });

  it('from a short row’s end, past its last cell, goes on to the next row', () => {
    const e = editor(RAGGED.replace('| 2\n', '| 2⟨\n'));
    navigateTableCell(e.view, 1);
    expect(caretOf(e)).toEqual([4, 2]);
    expect(e.text()).toBe(RAGGED);
  });

  it('adds a full row after a short last row, exactly as Insert row below does', () => {
    const short = lines('| A | B |', '| - | - |', '| 1 |');
    const e = editor(short.replace('| 1', '| ⟨1'));
    const viaMenu = editor(short.replace('| 1', '| ⟨1'));
    rowBelow(viaMenu.view);
    expect(navigateTableCell(e.view, 1)).toEqual({ handled: true, added: true });
    expect(e.text()).toBe(viaMenu.text());
    expect(e.text()).toBe(lines(short, '|   |   |'));
  });
});

describe('WP03B-3 D: Tab from the last cell adds a row by Insert row below', () => {
  it('adds exactly one empty row of the table’s columns, its first cell the caret, as one Undo step', () => {
    const e = editor(markIn(NAV, '| Bo | *Dev* | ⟨|'));
    const viaMenu = editor(markIn(NAV, '| Bo | *Dev* | ⟨|'));
    rowBelow(viaMenu.view);
    expect(navigateTableCell(e.view, 1)).toEqual({ handled: true, added: true });
    const result = NAV.replace('| Bo | *Dev* | |\n', '| Bo | *Dev* | |\n|   |   |   |\n');
    expect(e.text()).toBe(result);
    expect(e.text()).toBe(viaMenu.text());
    expect(caretOf(e)).toEqual([8, 2]);
    expect(e.depth()).toBe(1);
    // Alignment, every other cell and the text around are kept.
    expect(renderedTables(e.text())[0]).toHaveLength(5);
    expect(renderedTables(e.text())[0][4]).toEqual(['', '', '']);
    expect(e.text().split('\n')[3]).toBe('| :--- | :---: | ---: |');
    e.undo();
    expect(e.text()).toBe(NAV);
    e.redo();
    expect(e.text()).toBe(result);
    // Tab then goes on through the new row.
    e.view.dispatch({ selection: EditorSelection.cursor(posAt(result, 8, 2)) });
    walkCells(e, 1);
    expect(caretOf(e)).toEqual([8, 10]);
  });

  it('keeps typing before it as its own Undo step', () => {
    const e = editor(markIn(NAV, '| Bo | *Dev* | ⟨|'));
    typeAt(e, 'x');
    const typed = e.text();
    navigateTableCell(e.view, 1);
    expect(e.depth()).toBe(2);
    e.undo();
    expect(e.text()).toBe(typed);
    e.undo();
    expect(e.text()).toBe(NAV);
  });

  it('gives a header-only table its first data row from the last header cell, and from its delimiter row', () => {
    const only = lines('Text', '', '| A | B |', '| :- | -: |', '', 'More');
    for (const marked of [only.replace('| B |', '| B ⟨|'), only.replace('-: |', '-: ⟨|')]) {
      const e = editor(marked);
      expect(navigateTableCell(e.view, 1)).toEqual({ handled: true, added: true });
      expect(e.text()).toBe(only.replace('-: |', '-: |\n|   |   |'));
      expect(caretOf(e)).toEqual([5, 2]);
      expect(renderedTables(e.text())[0]).toEqual([['A', 'B'], ['', '']]);
      e.undo();
      expect(e.text()).toBe(only);
    }
  });

  it('adds no row at the row limit, nor to a larger table, and truncates nothing', () => {
    const table = (count) => lines('| A | B |', '| - | - |', ...Array.from({ length: count }, (_, index) => `| ${index} | x |`));
    for (const count of [TABLE_LIMITS.rows, TABLE_LIMITS.rows + 3]) {
      const doc = table(count);
      const e = editor(`${doc.slice(0, -2)}⟨${doc.slice(-2)}`);
      const before = e.view.state;
      const result = navigateTableCell(e.view, 1);
      expect(result.handled).toBe(false);
      expect(result.reason).toMatch(/at most 20 data rows/);
      expect(e.view.state).toBe(before);
      // Every other move still works in it.
      expect(navigateTableCell(e.view, -1)).toEqual({ handled: true });
      expect(e.text()).toBe(doc);
    }
    // One row under the limit: one row more, then the limit.
    const under = table(TABLE_LIMITS.rows - 1);
    const e = editor(`${under.slice(0, -2)}⟨${under.slice(-2)}`);
    expect(navigateTableCell(e.view, 1)).toEqual({ handled: true, added: true });
    walkCells(e, 1);
    expect(navigateTableCell(e.view, 1).reason).toMatch(/at most 20 data rows/);
    expect(e.text()).toBe(lines(under, '|   |   |'));
  });

  it('adds nothing on a held key’s repeat', () => {
    const e = editor(markIn(NAV, '| Bo | *Dev* | ⟨|'));
    const before = e.view.state;
    expect(navigateTableCell(e.view, 1, { addRow: false })).toEqual({ handled: true });
    expect(e.view.state).toBe(before);
    expect(tableEditStates(before).edits.rowBelow).toBe(true);
  });
});

const CODE = lines(
  'Text',
  '',
  '```js title="a b"',
  'if (x) {',
  '  y();',
  '',
  '\tz();',
  '}',
  '```',
  '',
  '~~~',
  '    four',
  '~~~',
  '',
  '    indented code',
);

describe('WP03B-3 E: Tab and Shift+Tab indent and outdent fenced code', () => {
  const run = (e, direction) => indentCode(e.view, direction);

  it('indents and outdents one line by the editor’s unit, each its own Undo step', () => {
    const e = editor(markIn(CODE, 'if (⟨x) {'));
    expect(run(e, 1)).toEqual({ handled: true });
    expect(e.text()).toBe(CODE.replace('if (x) {', '  if (x) {'));
    expect(caretOf(e)).toEqual([4, 6]);
    expect(e.depth()).toBe(1);
    expect(run(e, 1)).toEqual({ handled: true });
    expect(e.depth()).toBe(2);
    expect(run(e, -1)).toEqual({ handled: true });
    expect(run(e, -1)).toEqual({ handled: true });
    expect(e.text()).toBe(CODE);
    // Nothing left to outdent: nothing changes, and Shift+Tab is Tab's own.
    const before = e.view.state;
    expect(run(e, -1)).toEqual({ handled: false });
    expect(e.view.state).toBe(before);
    expect(e.depth()).toBe(4);
    e.undo();
    expect(e.text()).toBe(CODE.replace('if (x) {', '  if (x) {'));
    e.undo();
    e.undo();
    e.undo();
    expect(e.text()).toBe(CODE);
  });

  it('indents a caret on an empty code line', () => {
    const e = editor(CODE.replace('y();\n\n', 'y();\n⟨\n'));
    run(e, 1);
    expect(e.text()).toBe(CODE.replace('y();\n\n', 'y();\n  \n'));
    expect(caretOf(e)).toEqual([6, 2]);
  });

  it('indents and outdents every selected line, keeping blank lines, tabs and the selection’s direction', () => {
    const from = CODE.indexOf('if (x)');
    const to = CODE.indexOf('}\n```') + 1;
    const indented = CODE.replace('if (x) {\n  y();\n\n\tz();\n}', '  if (x) {\n    y();\n\n\t\tz();\n  }');
    for (const [anchor, head] of [[from, to], [to, from]]) {
      const e = editorWith(CODE, [[anchor, head]]);
      run(e, 1);
      expect(e.text()).toBe(indented);
      const range = e.view.state.selection.main;
      expect(range.anchor > range.head).toBe(anchor > head);
      expect(e.text().slice(range.from, range.to)).toBe('if (x) {\n    y();\n\n\t\tz();\n  }');
      run(e, -1);
      expect(e.text()).toBe(CODE);
      run(e, -1);
      expect(e.text()).toBe(CODE.replace('  y();', 'y();').replace('\tz();', 'z();'));
      expect(e.depth()).toBe(3);
      e.undo();
      e.undo();
      expect(e.text()).toBe(indented);
      e.undo();
      expect(e.text()).toBe(CODE);
      e.redo();
      expect(e.text()).toBe(indented);
    }
  });

  it('leaves a selection ending at a line’s start off that line, as CodeMirror’s own indent does', () => {
    const e = editorWith(CODE, [[CODE.indexOf('  y();'), CODE.indexOf('\n\tz();')]]);
    run(e, 1);
    expect(e.text()).toBe(CODE.replace('  y();\n', '    y();\n'));
  });

  it('outdents a tab or a unit of spaces, never past a tab, never turning tabs into spaces', () => {
    const doc = lines('```', '\t\ttwo tabs', '   three', ' \tspace-tab', '```');
    const e = editorWith(doc, [[4, doc.length - 4]]);
    run(e, -1);
    expect(e.text()).toBe(lines('```', '\ttwo tabs', ' three', '\tspace-tab', '```'));
    run(e, 1);
    expect(e.text()).toBe(lines('```', '\t\ttwo tabs', '   three', '\t\tspace-tab', '```'));
  });

  it('works in backtick and tilde fences, unclosed fences too, and keeps every fence, language and metadata', () => {
    const tilde = editor(markIn(CODE, '    fo⟨ur'));
    run(tilde, 1);
    expect(tilde.text()).toBe(CODE.replace('    four', '      four'));
    run(tilde, -1);
    run(tilde, -1);
    expect(tilde.text()).toBe(CODE.replace('    four', '  four'));
    expect(tilde.text()).toContain('```js title="a b"\n');
    const unclosed = editor(lines('```py', 'a = 1', '⟨b = 2'));
    run(unclosed, 1);
    expect(unclosed.text()).toBe(lines('```py', 'a = 1', '  b = 2'));
    // The renderer still reads the same code with the same language.
    const rendered = html(CODE.replace('if (x) {', '  if (x) {'));
    expect(rendered).toContain('language-js');
    expect(rendered).toContain('  if (x) {');
  });

  it('never indents a fence line, the text around a block, indented code or a block in a list or quote', () => {
    const notCode = [
      markIn(CODE, '```j⟨s'),
      CODE.replace('}\n```', '}\n``⟨`'),
      markIn(CODE, 'Te⟨xt'),
      markIn(CODE, '    indented⟨ code'),
      lines('- item', '', '  ```', '  ⟨code', '  ```'),
      lines('> ```', '> ⟨code', '> ```'),
      lines('<div>', '', '```', '⟨code', '```'),
    ];
    for (const marked of notCode) {
      const e = editor(marked);
      const before = e.view.state;
      expect(codeIndentChange(before, 1), marked).toBeNull();
      expect(run(e, 1), marked).toEqual({ handled: false });
      expect(run(e, -1), marked).toEqual({ handled: false });
      expect(e.view.state).toBe(before);
    }
    // A selection reaching from code over its fence or into the text after,
    // or a second caret outside code.
    const start = CODE.indexOf('  y();');
    for (const ranges of [[[CODE.indexOf('```js'), start]], [[start, CODE.indexOf('~~~\n    four')]], [[start], [CODE.indexOf('Text')]]]) {
      const e = editorWith(CODE, ranges);
      expect(run(e, 1), JSON.stringify(ranges)).toEqual({ handled: false });
      expect(e.text()).toBe(CODE);
    }
  });

  it('indents several carets in code, each line once, the primary kept', () => {
    const a = CODE.indexOf('y();');
    const b = CODE.indexOf('four');
    const e = editorWith(CODE, [[a], [a + 1], [b]], 2);
    run(e, 1);
    expect(e.text()).toBe(CODE.replace('  y();', '    y();').replace('    four', '      four'));
    expect(e.view.state.selection.ranges).toHaveLength(3);
    expect(e.view.state.selection.mainIndex).toBe(2);
    expect(e.depth()).toBe(1);
  });
});

describe('WP03B-3 F: Enter on a tab-indented code line keeps its tabs', () => {
  it('starts the new line with the same leading tabs and spaces; elsewhere CodeMirror’s Enter is kept', () => {
    const doc = lines('```', '\t  tabbed', 'plain', '    spaces', '```', '', '\tnot code');
    const at = (line, column) => {
      const state = EditorState.create({ doc, selection: EditorSelection.cursor(posAt(doc, line, column)), extensions: [markdown({ base: markdownLanguage })] });
      return codeNewlineChange(state);
    };
    const spec = at(2, 9);
    expect(spec.changes).toEqual({ from: posAt(doc, 2, 9), insert: '\n\t  ' });
    expect(spec.selection.head).toBe(posAt(doc, 2, 9) + 4);
    // Only the whitespace before the caret.
    expect(at(2, 1).changes.insert).toBe('\n\t');
    // No tab: CodeMirror's own Enter already keeps the spaces.
    expect(at(3, 5)).toBeNull();
    expect(at(4, 10)).toBeNull();
    // Not code; a fence line.
    expect(at(7, 9)).toBeNull();
    expect(at(1, 3)).toBeNull();
  });
});

// ── WP03B-3-F1: outdent never closes a fenced block early ──
describe('WP03B-3-F1 A: Shift+Tab never turns a code line into its block’s closing fence', () => {
  const REFUSED = 'Outdenting would make a code line close its block early, so nothing was outdented.';
  // The fenced blocks the renderer reads.
  const pres = (source) => (html(source).match(/<pre>/g) || []).length;
  // An editor whose every dispatch is counted.
  function counted(doc, ranges, main = 0) {
    const e = editorWith(doc, ranges, main);
    const dispatch = e.view.dispatch;
    e.dispatched = 0;
    e.view.dispatch = (spec) => {
      e.dispatched += 1;
      dispatch(spec);
    };
    return e;
  }
  // Shift+Tab refuses: no transaction, the very same state (source, every
  // selection, its direction, the primary and history), the reason given.
  function expectRefused(doc, ranges, main = 0) {
    const e = counted(doc, ranges, main);
    const before = e.view.state;
    expect(codeIndentChange(before, -1), JSON.stringify(ranges)).toEqual({ refused: REFUSED });
    expect(indentCode(e.view, -1)).toEqual({ handled: false, reason: REFUSED });
    expect(e.dispatched).toBe(0);
    expect(e.view.state).toBe(before);
    expect(e.text()).toBe(doc);
    return e;
  }

  const ORIGINAL = lines('```', 'alpha', '    ```', 'omega', '```', '', 'Tail');

  it('refuses the original reproduction, which the renderer would read as a closed block and a new one', () => {
    // As written: one block holding alpha, ``` and omega; Tail a paragraph.
    expect(pres(ORIGINAL)).toBe(1);
    expect(html(ORIGINAL)).toContain('alpha\n    ```\nomega');
    expect(html(ORIGINAL)).toContain('<p>Tail</p>');
    // Outdented by two spaces, the renderer would close the block at line 3,
    // make omega a paragraph and the old closing fence an opener taking Tail.
    const outdented = ORIGINAL.replace('    ```', '  ```');
    expect(html(outdented)).toContain('<p>omega</p>');
    expect(html(outdented)).not.toContain('<p>Tail</p>');
    expectRefused(ORIGINAL, [[posAt(ORIGINAL, 3, 4)]]);
    expect(html(ORIGINAL)).toContain('<p>Tail</p>');
  });

  it('refuses tilde fences, tabs and mixed whitespace, longer markers, trailing whitespace, unclosed blocks and indented openers', () => {
    const unsafe = [
      // Tilde fence.
      lines('~~~', 'alpha', '    ~~~', 'omega', '~~~', '', 'Tail'),
      // One tab and two spaces (six columns): the tab goes, two columns stay.
      lines('```', 'alpha', '\t  ```', 'omega', '```', '', 'Tail'),
      // One tab (four columns): removing it leaves none.
      lines('```', 'alpha', '\t```', 'omega', '```', '', 'Tail'),
      // Five spaces: two go, three columns stay.
      lines('```', 'alpha', '     ```', 'omega', '```', '', 'Tail'),
      // A longer interior marker closes a shorter fence.
      lines('```', 'alpha', '    `````', 'omega', '```', '', 'Tail'),
      // A four-marker fence closed by four, or by more.
      lines('````py', 'alpha', '    ````', 'omega', '````', '', 'Tail'),
      lines('~~~~~', 'alpha', '    ~~~~~~', 'omega', '~~~~~', '', 'Tail'),
      // Trailing spaces and a tab after the marker still close.
      lines('```', 'alpha', '    ```  \t', 'omega', '```', '', 'Tail'),
      // An unclosed block (running to the note's end) would be closed.
      lines('```js', 'alpha', '    ```', 'omega', 'Tail'),
      // The opening fence's own indentation does not change the closing rule.
      lines('  ```', 'alpha', '    ```', 'omega', '  ```', '', 'Tail'),
    ];
    for (const doc of unsafe) {
      const line = doc.split('\n')[2];
      // The renderer reads the outdented candidate differently: the refused
      // line really would close the block.
      const unit = line[0] === '\t' ? 1 : Math.min(/^ */.exec(line)[0].length, 2);
      const candidate = doc.replace(line, line.slice(unit));
      expect(html(doc), JSON.stringify(doc)).not.toContain('<p>omega</p>');
      expect(pres(doc), JSON.stringify(doc)).toBe(1);
      expect(html(candidate), JSON.stringify(doc)).toMatch(/<p>omega(?:<\/p>|<br)/);
      expectRefused(doc, [[posAt(doc, 3, line.length)]]);
      expect(html(doc)).not.toContain('<p>omega</p>');
    }
  });

  it('refuses a whole several-line selection, in either direction, outdenting none of its lines', () => {
    const doc = lines('```', '    alpha', '    ```', '    omega', '```', '', 'Tail');
    const from = posAt(doc, 2, 0);
    const to = posAt(doc, 4, 9);
    // Alone, alpha would outdent.
    expect(codeIndentChange(editorWith(doc, [[from, posAt(doc, 2, 9)]]).view.state, -1).changes.empty).toBe(false);
    for (const [anchor, head] of [[from, to], [to, from]]) {
      const e = expectRefused(doc, [[anchor, head]]);
      expect(e.view.state.selection.main.anchor).toBe(anchor);
      expect(e.view.state.selection.main.head).toBe(head);
    }
  });

  it('refuses every selection when one of several would be unsafe, keeping the primary', () => {
    const doc = lines('```', '    safe', '```', '', '~~~', 'x', '    ~~~', 'y', '~~~');
    const ranges = [[posAt(doc, 2, 6)], [posAt(doc, 6, 1)], [posAt(doc, 7, 2), posAt(doc, 7, 6)]];
    // Alone, the first caret would outdent.
    expect(codeIndentChange(editorWith(doc, [ranges[0]]).view.state, -1).changes.empty).toBe(false);
    const e = expectRefused(doc, ranges, 2);
    expect(e.view.state.selection.ranges.map(({ anchor, head }) => [anchor, head]))
      .toEqual(ranges.map(([anchor, head]) => [anchor, head ?? anchor]));
    expect(e.view.state.selection.mainIndex).toBe(2);
  });

  it('keeps earlier intentional edits undoable, adding no history of its own', () => {
    const e = editorWith(ORIGINAL, [[posAt(ORIGINAL, 2, 0)]]);
    expect(indentCode(e.view, 1)).toEqual({ handled: true });
    const indented = ORIGINAL.replace('alpha', '  alpha');
    expect(e.text()).toBe(indented);
    expect(e.depth()).toBe(1);
    e.view.dispatch({ selection: EditorSelection.cursor(posAt(indented, 3, 4)) });
    const before = e.view.state;
    expect(indentCode(e.view, -1)).toEqual({ handled: false, reason: REFUSED });
    expect(e.view.state).toBe(before);
    expect(e.depth()).toBe(1);
    e.undo();
    expect(e.text()).toBe(ORIGINAL);
    e.redo();
    expect(e.text()).toBe(indented);
  });

  it('still outdents fence-like code the renderer keeps inside the block', () => {
    const safe = [
      // Four columns stay: still code.
      [lines('```', 'alpha', '      ```', 'omega', '```', '', 'Tail'), '    ```'],
      // A tab stays: four columns.
      [lines('```', 'alpha', '\t\t```', 'omega', '```', '', 'Tail'), '\t```'],
      [lines('```', 'alpha', ' \t```', 'omega', '```', '', 'Tail'), '\t```'],
      [lines('```', 'alpha', '  \t```', 'omega', '```', '', 'Tail'), '\t```'],
      [lines('```', 'alpha', '\t\t  ```', 'omega', '```', '', 'Tail'), '\t  ```'],
      // The other marker.
      [lines('```', 'alpha', '    ~~~', 'omega', '```', '', 'Tail'), '  ~~~'],
      [lines('~~~', 'alpha', '    ```', 'omega', '~~~', '', 'Tail'), '  ```'],
      // Too short to close a longer fence.
      [lines('````', 'alpha', '    ```', 'omega', '````', '', 'Tail'), '  ```'],
      [lines('~~~~~', 'alpha', '    ~~~~', 'omega', '~~~~~', '', 'Tail'), '  ~~~~'],
      // Text after the marker: never a closing fence.
      [lines('```', 'alpha', '    ``` js', 'omega', '```', '', 'Tail'), '  ``` js'],
      [lines('~~~', 'alpha', '    ~~~ x', 'omega', '~~~', '', 'Tail'), '  ~~~ x'],
      // Ordinary code, with a language and metadata.
      [lines('```js title="a"', 'alpha', '    return 1;', 'omega', '```', '', 'Tail'), '  return 1;'],
    ];
    for (const [doc, after] of safe) {
      const line = doc.split('\n')[2];
      const expected = doc.replace(line, after);
      for (const [anchor, head] of [[posAt(doc, 2, 0), posAt(doc, 3, line.length)], [posAt(doc, 3, line.length), posAt(doc, 2, 0)]]) {
        const e = editorWith(doc, [[anchor, head]]);
        expect(indentCode(e.view, -1), JSON.stringify(doc)).toEqual({ handled: true });
        expect(e.text()).toBe(expected);
        const range = e.view.state.selection.main;
        expect(range.anchor > range.head).toBe(anchor > head);
        expect(e.depth()).toBe(1);
        // The renderer reads the same one block (its fence, language and
        // metadata kept) and the same Markdown after it.
        expect(pres(expected), JSON.stringify(expected)).toBe(1);
        expect(html(expected)).not.toContain('<p>omega</p>');
        expect(html(expected)).toContain('<p>Tail</p>');
        expect(expected.split('\n')[0]).toBe(doc.split('\n')[0]);
        e.undo();
        expect(e.text()).toBe(doc);
        e.redo();
        expect(e.text()).toBe(expected);
      }
    }
  });
});
