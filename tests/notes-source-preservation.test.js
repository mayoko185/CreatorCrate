import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { EditorState } from '@codemirror/state';
import { createApp } from '../src/app.js';
import { closeDatabase, openDatabase, runMigrations } from '../src/db.js';
import { ensureAuthEnablement } from '../src/auth/auth-state.js';
import { getDisabledModeCsrf } from './helpers/auth.js';
import { enhanceNotesEditor } from '../src/static/client/notes-editor.js';
import {
  describeNoteDialogSubmission,
  noteDialogDraftSaved,
  noteDialogIsDirty,
  noteDialogSubmissionSaved,
  noteDialogBodyIsDraft,
  noteDialogChangedSince,
  readNoteDialogBaseline,
  readNoteDialogDraft,
  resetNoteDialogBody,
  setNoteDialogBaseline,
} from '../src/static/client/note-dialog-dirty.js';
import {
  markdownBodyUnchanged,
  normalizeMarkdownLineEndings,
  readAuthoritativeMarkdown,
  textareaRenderOf,
} from '../src/static/client/notes-markdown-source.js';

// Notes Editor WP02: Markdown source preservation. Each fixture has line
// endings and whitespace an accidental normalization would change; every
// comparison is of exact strings (failures print them JSON-escaped).
const SOURCE_FIXTURES = {
  'A LF only': '# Title\n\nParagraph one.\nLine two.\n',
  'B CRLF only': '# Title\r\n\r\nParagraph one.\r\nLine two.\r\n',
  'C mixed CRLF, LF and CR': '# Mixed\r\nLF line\nCRLF line\r\n\r\nlone CR\rend\n',
  'D leading blank lines': '\n\n\r\nStarts after blank lines\n',
  'E trailing blank lines': 'Body\n\n\n\r\n\r\n',
  'F no final newline': 'No final newline',
  'G multiple final newlines': 'Ends\n\n\n',
  'H tabs and trailing spaces': '\tIndented\twith tabs   \r\nTrailing spaces   \n  \t  \n',
  'I hard breaks': 'Line one  \r\nLine two\\\r\nLine three  \n',
  'J fenced code indentation': '```js\r\nfunction f() {\r\n\tif (x) {\r\n        return 1;   \r\n\t}\r\n}\r\n```\r\n',
  'K empty': '',
  'K2 whitespace only': ' \r\n\t\n ',
  'L untrusted characters': '</script><script>alert(1)</script>\r\n<!-- x --> </textarea> &amp; "q" \'s\' \\    \u{1F600} ]]> <img src=x onerror=alert(1)>\r\n',
};
const FIXTURE_ENTRIES = Object.entries(SOURCE_FIXTURES);

const escaped = (value) => JSON.stringify(value);
// What CodeMirror's own document model makes of a source.
const codeMirrorDoc = (value) => EditorState.create({ doc: value }).doc.toString();

describe('WP02 source helpers', () => {
  it.each(FIXTURE_ENTRIES)('%s: the editor baseline is the source with LF line endings and nothing else changed', (_name, source) => {
    const baseline = normalizeMarkdownLineEndings(source);
    expect(escaped(baseline)).toBe(escaped(source.replace(/\r\n/g, '\n').replace(/\r/g, '\n')));
    // Exactly what CodeMirror shows for it.
    expect(escaped(codeMirrorDoc(source))).toBe(escaped(baseline));
    expect(markdownBodyUnchanged(baseline, source)).toBe(true);
    expect(markdownBodyUnchanged(source, source)).toBe(true);
  });

  it('tells an intentional change from the baseline, whitespace and final newlines included', () => {
    const source = SOURCE_FIXTURES['B CRLF only'];
    expect(markdownBodyUnchanged('# Title\n\nParagraph one.\nLine two.', source)).toBe(false);
    expect(markdownBodyUnchanged('# Title\n\nParagraph one.\nLine two.\n\n', source)).toBe(false);
    expect(markdownBodyUnchanged(' # Title\n\nParagraph one.\nLine two.\n', source)).toBe(false);
    expect(markdownBodyUnchanged('', '')).toBe(true);
    expect(markdownBodyUnchanged('x', null)).toBe(false);
  });

  it('knows what a textarea parsed from the source holds', () => {
    expect(textareaRenderOf('\n\r\nBody')).toBe('\nBody');
    expect(textareaRenderOf('\r\nBody')).toBe('Body');
    expect(textareaRenderOf('Body\r\n')).toBe('Body\n');
  });

  it('reads the authoritative source from the baseline JSON only', () => {
    const form = (text) => ({ querySelector: () => (text === undefined ? null : { textContent: text }) });
    expect(readAuthoritativeMarkdown(form(JSON.stringify({ content: 'a\r\nb' })))).toBe('a\r\nb');
    expect(readAuthoritativeMarkdown(form('{"content":1}'))).toBeNull();
    expect(readAuthoritativeMarkdown(form('not json'))).toBeNull();
    expect(readAuthoritativeMarkdown(form(undefined))).toBeNull();
  });
});

// A Notes form as the adapter and the dirty guard read it: title, hidden
// source textarea, saved baseline JSON, no connections.
function makeNotesForm(authoritative, { title = 'Page', textareaValue = textareaRenderOf(authoritative) } = {}) {
  const listeners = [];
  const textarea = { name: 'content', value: textareaValue, hidden: false, setAttribute() {} };
  const titleInput = { value: title };
  const baselineNode = {
    textContent: JSON.stringify({ title, content: authoritative, projectIds: [], assetIds: [], assets: [] }),
  };
  const host = {};
  const form = {
    dataset: {},
    querySelector(selector) {
      if (selector === '[data-notes-editor-host]') return host;
      if (selector === '[data-notes-editor-source]') return textarea;
      if (selector === '[data-note-dialog-baseline]') return baselineNode;
      if (selector === '[name="title"]') return titleInput;
      return null;
    },
    querySelectorAll: () => [],
    addEventListener(type, handler) { listeners.push({ type, handler }); },
    removeEventListener(type, handler) {
      const index = listeners.findIndex((listener) => listener.type === type && listener.handler === handler);
      if (index >= 0) listeners.splice(index, 1);
    },
  };
  const scope = { querySelectorAll: () => [form] };
  // The entry list a submission builds (FormData from the form's controls), as
  // the browser hands it to any `formdata` listeners, then URL-encoded as the
  // dialog binder sends it. A request's own list is then handed to the Notes
  // editor (WP02-F1: app-dialogs.js prepareRequestData → chapter-dialogs.js →
  // prepareSubmission), and only that one; `inSubmission: false` is a FormData
  // built at any other time, which nobody shapes.
  const entries = ({ inSubmission = true } = {}) => {
    if (inSubmission) listeners.filter((listener) => listener.type === 'submit').forEach((listener) => listener.handler({}));
    const formData = new FormData();
    formData.append('_csrf', 'token');
    formData.append('title', titleInput.value);
    formData.append(textarea.name, textarea.value);
    listeners.filter((listener) => listener.type === 'formdata').forEach((listener) => listener.handler({ formData }));
    if (inSubmission) form.__creatorCrateNotesEditor?.prepareSubmission?.(formData);
    return formData;
  };
  const submit = () => new URLSearchParams(entries());
  return { form, scope, textarea, titleInput, baselineNode, listeners, submit, entries };
}

// CodeMirror's document model behind the adapter's factory interface.
function makeCodeMirrorStub() {
  const created = [];
  const factory = (target) => {
    let state = EditorState.create({ doc: target.textarea.value });
    const editor = {
      getMarkdown: () => state.doc.toString(),
      setMarkdown(value) { state = EditorState.create({ doc: String(value ?? '') }); },
      type(value) { state = EditorState.create({ doc: value }); },
      destroy() {},
    };
    created.push({ initialTextarea: target.textarea.value, editor });
    return editor;
  };
  return { created, load: () => factory };
}

const settle = () => new Promise((resolve) => { setTimeout(resolve, 0); });

async function mountCodeMirror(authoritative, options) {
  const fixture = makeNotesForm(authoritative, options);
  const stub = makeCodeMirrorStub();
  enhanceNotesEditor(fixture.scope, { loadEditor: stub.load });
  await settle();
  expect(stub.created).toHaveLength(1);
  return { ...fixture, editor: stub.created[0].editor, initialTextarea: stub.created[0].initialTextarea };
}

describe('WP02 CodeMirror adapter source preservation', () => {
  it.each(FIXTURE_ENTRIES)('%s: opens on the normalized baseline, clean, and an unchanged save leaves the body out', async (_name, source) => {
    const page = await mountCodeMirror(source);
    // The editor starts from the whole baseline, leading newlines included.
    expect(escaped(page.initialTextarea)).toBe(escaped(normalizeMarkdownLineEndings(source)));
    expect(escaped(page.editor.getMarkdown())).toBe(escaped(normalizeMarkdownLineEndings(source)));
    expect(page.form.__creatorCrateNotesEditor.preservesSource).toBe(true);
    expect(page.form.__creatorCrateNotesEditor.bodyUnchanged()).toBe(true);
    expect(noteDialogIsDirty(page.form, readNoteDialogBaseline(page.form))).toBe(false);
    // Title-only: the title travels, the body does not.
    page.titleInput.value = 'Renamed';
    expect(noteDialogIsDirty(page.form, readNoteDialogBaseline(page.form))).toBe(true);
    const payload = page.submit();
    expect(payload.get('title')).toBe('Renamed');
    expect(payload.has('content')).toBe(false);
    // The authoritative source itself is untouched.
    expect(escaped(readAuthoritativeMarkdown(page.form))).toBe(escaped(source));
  });

  it('sends an intentional edit exactly as the editor holds it, with LF, and Undo back sends nothing again', async () => {
    const source = SOURCE_FIXTURES['C mixed CRLF, LF and CR'];
    const page = await mountCodeMirror(source);
    const edited = `${normalizeMarkdownLineEndings(source)}Added  \n\n`;
    page.editor.type(edited);
    expect(noteDialogIsDirty(page.form, readNoteDialogBaseline(page.form))).toBe(true);
    // The textarea may lag or be normalized; the entry list is the editor's.
    page.textarea.value = 'stale';
    expect(escaped(page.submit().get('content'))).toBe(escaped(edited));

    page.editor.type(normalizeMarkdownLineEndings(source));
    expect(noteDialogIsDirty(page.form, readNoteDialogBaseline(page.form))).toBe(false);
    expect(page.submit().has('content')).toBe(false);
  });

  it('keeps a draft textarea as it is rather than replacing it with the baseline', async () => {
    const page = await mountCodeMirror('\nSaved', { textareaValue: 'Draft typed before load' });
    expect(page.initialTextarea).toBe('Draft typed before load');
    expect(page.form.__creatorCrateNotesEditor.bodyUnchanged()).toBe(false);
    expect(page.submit().get('content')).toBe('Draft typed before load');
  });

  it('leaves a disabled or nameless source alone', async () => {
    const page = await mountCodeMirror('a\r\nb');
    page.editor.type('changed');
    const formData = new FormData();
    formData.append('title', 'x');
    expect(page.form.__creatorCrateNotesEditor.prepareSubmission(formData)).toEqual({ contentIncluded: false });
    expect(formData.has('content')).toBe(false);
    page.textarea.name = '';
    const unnamed = page.entries();
    expect([...unnamed.keys()]).toEqual(['_csrf', 'title', '']);
  });

  it('leaves a FormData built outside a submission as the controls make it', async () => {
    const page = await mountCodeMirror('a\r\nb');
    expect([...page.entries({ inSubmission: false }).keys()]).toEqual(['_csrf', 'title', 'content']);
    expect(page.entries({ inSubmission: false }).get('content')).toBe('a\nb');
    // A submission's own entry list, then a later one outside it, in the same
    // task: no flag or timer carries the omission over (WP02-F1 F4).
    expect(page.entries().has('content')).toBe(false);
    expect(page.entries({ inSubmission: false }).get('content')).toBe('a\nb');
    expect(page.entries({ inSubmission: false }).get('content')).toBe('a\nb');
    // The adapter adds no listener that could reach another entry list.
    expect(page.listeners.map((listener) => listener.type)).toEqual(['submit']);
  });

  it('compares with the replaced baseline after a confirmed save or read', async () => {
    const page = await mountCodeMirror('Old\r\nbody\r\n');
    const saved = 'New\nbody\n';
    page.editor.type(saved);
    expect(page.form.__creatorCrateNotesEditor.bodyUnchanged()).toBe(false);
    // The server's saved baseline (POST /notes/:id JSON `values`) replaces it.
    setNoteDialogBaseline(page.form, { title: 'Page', content: saved, projectIds: [], assetIds: [], assets: [] });
    expect(page.form.__creatorCrateNotesEditor.bodyUnchanged()).toBe(true);
    expect(noteDialogIsDirty(page.form, readNoteDialogBaseline(page.form))).toBe(false);
    // The old body is now a change, and is sent in full.
    page.editor.type('Old\nbody\n');
    expect(page.submit().get('content')).toBe('Old\nbody\n');
  });

  it('Discard restores the normalized baseline and keeps the authoritative source for the next save', async () => {
    const source = SOURCE_FIXTURES['B CRLF only'];
    const page = await mountCodeMirror(source);
    page.editor.type('discard me');
    page.titleInput.value = 'Also discarded';
    page.form.__creatorCrateNotesEditor.resetMarkdown(readNoteDialogBaseline(page.form).content);
    page.titleInput.value = readNoteDialogBaseline(page.form).title;
    expect(escaped(page.editor.getMarkdown())).toBe(escaped(normalizeMarkdownLineEndings(source)));
    expect(noteDialogIsDirty(page.form, readNoteDialogBaseline(page.form))).toBe(false);
    expect(escaped(readAuthoritativeMarkdown(page.form))).toBe(escaped(source));
    expect(page.submit().has('content')).toBe(false);
  });

  it('a draft kept from an unconfirmed save is saved once the read shows its source, in either form', () => {
    const draft = { title: 'T', content: 'a\nb\n', contentLineEndingsNormalized: true, location: '', projectIds: [], assetIds: [] };
    const read = { title: 'T', content: 'a\r\nb\r\n', projectIds: [], assetIds: [] };
    expect(noteDialogDraftSaved(draft, read)).toBe(true);
    expect(noteDialogDraftSaved(draft, { ...read, content: 'a\nb\n' })).toBe(true);
    expect(noteDialogDraftSaved(draft, { ...read, content: 'a\r\nb' })).toBe(false);
  });
});

// WP04B: the legacy Toast UI engine, which compared exactly and sent the
// textarea body, is gone. A form that declares no engine is mounted with
// CodeMirror like every other, with its source preservation.
describe('WP04B: a Notes form that declares no engine is mounted with CodeMirror', () => {
  it('compares in LF form, leaves an unchanged body out, adds no entry-list listener and refuses native submission', async () => {
    const page = makeNotesForm('a\r\nb');
    const stub = makeCodeMirrorStub();
    const asked = [];
    enhanceNotesEditor(page.scope, { loadEditor: (engineName) => { asked.push(engineName); return stub.load(); } });
    await settle();
    expect(asked).toEqual(['codemirror']);
    expect(stub.created).toHaveLength(1);
    expect(page.form.__creatorCrateNotesEditor.preservesSource).toBe(true);
    expect(page.form.__creatorCrateNotesEditor.bodyUnchanged()).toBe(true);
    expect(page.listeners.map((listener) => listener.type)).toEqual(['submit']);
    expect(readNoteDialogDraft(page.form)).toHaveProperty('contentLineEndingsNormalized', true);
    expect(noteDialogIsDirty(page.form, readNoteDialogBaseline(page.form))).toBe(false);
    expect(page.submit().has('content')).toBe(false);
    // A FormData built outside a submission is shaped only when handed over.
    const formData = page.entries({ inSubmission: false });
    expect(formData.get('content')).toBe('a\nb');
    expect(page.form.__creatorCrateNotesEditor.prepareSubmission(formData)).toEqual({ contentIncluded: false });
    expect(formData.has('content')).toBe(false);
    expect(page.form.__creatorCrateNotesEditor.refusesNativeSubmission).toBe(true);
  });

  it('builds no other editor when what the loader answers is not CodeMirror’s factory', async () => {
    const page = makeNotesForm('a\r\nb');
    let constructed = 0;
    // A legacy constructor-style module (as Toast UI's was) is never constructed.
    class LegacyEditor { constructor() { constructed += 1; } }
    const warn = globalThis.console.warn;
    globalThis.console.warn = () => {};
    try {
      enhanceNotesEditor(page.scope, { loadEditor: () => LegacyEditor });
      await settle();
    } finally {
      globalThis.console.warn = warn;
    }
    expect(constructed).toBe(0);
    expect(page.textarea.hidden).toBe(false);
    expect(page.form.dataset.notesEditorBound).toBeUndefined();
    expect(page.form.__creatorCrateNotesEditor.getMarkdown()).toBe('a\nb');
    expect(page.form.__creatorCrateNotesEditor.refusesNativeSubmission).toBe(true);
  });
});

describe('WP02-F1 F2: the editor mounts from the editable textarea as it is', () => {
  // The CodeMirror module held back, as a slow asset request would.
  async function mountHeld(authoritative) {
    const fixture = makeNotesForm(authoritative);
    const stub = makeCodeMirrorStub();
    let release;
    const held = new Promise((resolve) => { release = resolve; });
    enhanceNotesEditor(fixture.scope, { loadEditor: () => held.then(() => stub.load()) });
    return {
      ...fixture,
      stub,
      mount: async () => {
        release();
        await settle();
        expect(stub.created).toHaveLength(1);
        return stub.created[0].editor;
      },
    };
  }

  const SOURCE = '\r\noriginal  \r\n';

  it('exposes the whole normalized source in the fallback textarea before the editor loads', async () => {
    const page = await mountHeld(SOURCE);
    expect(escaped(page.textarea.value)).toBe(escaped('\noriginal  \n'));
    expect(page.form.__creatorCrateNotesEditor.bodyUnchanged()).toBe(true);
    expect(page.submit().has('content')).toBe(false);
    const editor = await page.mount();
    expect(escaped(editor.getMarkdown())).toBe(escaped('\noriginal  \n'));
    expect(noteDialogIsDirty(page.form, readNoteDialogBaseline(page.form))).toBe(false);
  });

  it.each([
    ['deletes the first blank line (the reported case)', 'original  \n'],
    ['adds a blank line', '\n\noriginal  \n'],
    ['edits body text', '\nchanged  \n'],
    ['edits significant trailing whitespace', '\noriginal\n'],
  ])('an early edit that %s survives mounting, is dirty and is saved', async (_name, typed) => {
    const page = await mountHeld(SOURCE);
    page.textarea.value = typed;
    expect(noteDialogIsDirty(page.form, readNoteDialogBaseline(page.form))).toBe(true);
    const editor = await page.mount();
    expect(escaped(page.stub.created[0].initialTextarea)).toBe(escaped(typed));
    expect(escaped(editor.getMarkdown())).toBe(escaped(typed));
    expect(noteDialogIsDirty(page.form, readNoteDialogBaseline(page.form))).toBe(true);
    expect(escaped(page.submit().get('content'))).toBe(escaped(typed));
  });

  it('a draft restored to the baseline while loading (Discard) mounts clean and sends nothing', async () => {
    const page = await mountHeld(SOURCE);
    page.textarea.value = 'original  \n';
    page.form.__creatorCrateNotesEditor.resetMarkdown(readNoteDialogBaseline(page.form).content);
    // The textarea value setter keeps CR LF in this fixture; a browser's turns it to LF.
    page.textarea.value = normalizeMarkdownLineEndings(page.textarea.value);
    const editor = await page.mount();
    expect(escaped(editor.getMarkdown())).toBe(escaped('\noriginal  \n'));
    expect(page.form.__creatorCrateNotesEditor.bodyUnchanged()).toBe(true);
    expect(page.submit().has('content')).toBe(false);
  });

  it('a draft rendered back into the textarea is never replaced by the baseline, before or after loading', async () => {
    const page = await mountHeld('\nSaved');
    page.textarea.value = 'Saved';
    // Mounting reads the textarea once, as it is, and does not re-read the baseline.
    const editor = await page.mount();
    expect(editor.getMarkdown()).toBe('Saved');
    expect(page.submit().get('content')).toBe('Saved');
  });
});

describe('WP02-F1 F3/F1: a request is described as it was sent and judged on that alone', () => {
  const baselineOf = (content, title = 'T') => ({ title, content, projectIds: [], assetIds: [], assets: [] });

  it('records an omitted body, and an included one exactly as sent', async () => {
    const page = await mountCodeMirror('old\r\n', { title: 'T' });
    page.titleInput.value = 'Renamed';
    const omittedList = page.entries({ inSubmission: false });
    const omitted = describeNoteDialogSubmission(page.form, omittedList);
    expect(omittedList.has('content')).toBe(false);
    expect(omitted).toMatchObject({ contentIncluded: false, draft: { title: 'Renamed', content: 'old\n' } });
    expect(omitted).not.toHaveProperty('content');

    page.editor.type('old\nnew\nlast');
    const includedList = page.entries({ inSubmission: false });
    const included = describeNoteDialogSubmission(page.form, includedList);
    expect(includedList.get('content')).toBe('old\nnew\nlast');
    expect(included).toMatchObject({ contentIncluded: true, content: 'old\nnew\nlast' });
  });

  it.each([
    ['LF sent, CRLF read (the reported case)', 'old\nnew\nlast', 'old\r\nnew\r\nlast'],
    ['CRLF sent, LF read', 'old\r\nnew\r\nlast', 'old\nnew\nlast'],
    ['LF sent, mixed read', 'old\nnew\nlast', 'old\r\nnew\rlast'],
    ['same title, different body', 'old\nnew\nlast', 'other'],
  ])('an included body confirms nothing unless matched exactly: %s', (_name, sent, read) => {
    const submission = { draft: { title: 'T', content: sent, contentLineEndingsNormalized: true, location: '', projectIds: [], assetIds: [] }, contentIncluded: true, content: sent };
    expect(noteDialogSubmissionSaved(submission, baselineOf(read))).toBe(false);
    // The dirty guard alone would still call an LF body equal to its CRLF source.
    if (!sent.includes('\r') && lfEqual(sent, read)) expect(noteDialogDraftSaved(submission.draft, baselineOf(read))).toBe(true);
    expect(noteDialogSubmissionSaved(submission, baselineOf(sent))).toBe(true);
    expect(noteDialogSubmissionSaved(submission, baselineOf(sent, 'Other'))).toBe(false);
  });

  it('an omitted body is no part of the outcome: its title (trimmed) and connections decide', () => {
    const submission = { draft: { title: ' Renamed ', content: 'old\n', contentLineEndingsNormalized: true, location: '', projectIds: ['1'], assetIds: [] }, contentIncluded: false };
    const concurrent = { ...baselineOf('\r\nConcurrent edit  \r\n', 'Renamed'), projectIds: ['1'] };
    expect(noteDialogSubmissionSaved(submission, concurrent)).toBe(true);
    expect(noteDialogSubmissionSaved(submission, { ...concurrent, title: 'Old' })).toBe(false);
    expect(noteDialogSubmissionSaved(submission, { ...concurrent, projectIds: [] })).toBe(false);
    expect(noteDialogSubmissionSaved(null, concurrent)).toBe(false);
  });
});

describe('WP02-F2 B: the outstanding exact write, from creation to its end', () => {
  const crlf = 'old\r\nnew\r\nlast';
  const lfBody = 'old\nnew\nlast';
  async function owed() {
    const page = await mountCodeMirror(crlf, { title: 'T' });
    page.editor.type(lfBody);
    const editor = page.form.__creatorCrateNotesEditor;
    editor.holdExactWrite(lfBody);
    return { ...page, notesEditor: editor };
  }
  const dirty = (page) => noteDialogIsDirty(page.form, readNoteDialogBaseline(page.form));

  it('without one, an untouched CRLF body is clean, and edit then Undo is clean again', async () => {
    const page = await mountCodeMirror(crlf, { title: 'T' });
    expect(page.form.__creatorCrateNotesEditor.outstandingExactWrite()).toBeNull();
    expect(dirty(page)).toBe(false);
    page.titleInput.value = 'Renamed';
    expect(page.submit().has('content')).toBe(false);
    page.titleInput.value = 'T';
    page.editor.type(`${lfBody}x`);
    expect(dirty(page)).toBe(true);
    page.editor.type(lfBody);
    expect(dirty(page)).toBe(false);
    expect(page.submit().has('content')).toBe(false);
  });

  it('while owed, the LF body is dirty against its CRLF form, and every retry sends it exactly', async () => {
    const page = await owed();
    expect(page.notesEditor.outstandingExactWrite()).toBe(lfBody);
    expect(dirty(page)).toBe(true);
    expect(noteDialogBodyIsDraft(page.form, readNoteDialogBaseline(page.form))).toBe(true);
    expect(page.submit().get('content')).toBe(lfBody);
    expect(page.submit().get('content')).toBe(lfBody);
    // An unrelated field edit leaves it owed.
    page.titleInput.value = 'Renamed';
    expect(page.notesEditor.outstandingExactWrite()).toBe(lfBody);
    expect(page.submit().get('content')).toBe(lfBody);
  });

  it('is fulfilled only by exactly its source, never by an equivalent or another one', async () => {
    const page = await owed();
    page.notesEditor.fulfilExactWrite(crlf);
    page.notesEditor.fulfilExactWrite('old\r\nnew\rlast');
    page.notesEditor.fulfilExactWrite('other');
    expect(page.notesEditor.outstandingExactWrite()).toBe(lfBody);
    page.notesEditor.fulfilExactWrite(lfBody);
    expect(page.notesEditor.outstandingExactWrite()).toBeNull();
    setNoteDialogBaseline(page.form, { title: 'T', content: lfBody, projectIds: [], assetIds: [], assets: [] });
    expect(dirty(page)).toBe(false);
    expect(page.submit().has('content')).toBe(false);
  });

  it('a newer body edit supersedes it: the older body is not replayed, even typed back', async () => {
    const page = await owed();
    page.editor.type(`${lfBody}!`);
    expect(page.notesEditor.outstandingExactWrite()).toBeNull();
    expect(page.submit().get('content')).toBe(`${lfBody}!`);
    page.editor.type(lfBody);
    expect(page.notesEditor.outstandingExactWrite()).toBeNull();
    expect(dirty(page)).toBe(false);
    expect(page.submit().has('content')).toBe(false);
  });

  it('Discard (reset to the baseline) ends it and restores the authoritative source; so does the editor going', async () => {
    const page = await owed();
    page.notesEditor.resetMarkdown(readNoteDialogBaseline(page.form).content);
    expect(page.notesEditor.outstandingExactWrite()).toBeNull();
    expect(escaped(page.editor.getMarkdown())).toBe(escaped(lfBody));
    expect(dirty(page)).toBe(false);
    expect(page.submit().has('content')).toBe(false);
    expect(escaped(readAuthoritativeMarkdown(page.form))).toBe(escaped(crlf));

    const other = await owed();
    other.notesEditor.destroy();
    expect(other.notesEditor.outstandingExactWrite()).toBeNull();
    // A fresh editor for the same Page (a reopened dialog) starts with none.
    const reopened = await mountCodeMirror(crlf, { title: 'T' });
    expect(reopened.form.__creatorCrateNotesEditor.outstandingExactWrite()).toBeNull();
    expect(dirty(reopened)).toBe(false);
  });

  // WP04B: the Toast UI form that never held one is gone; a form that
  // declares no engine is CodeMirror's and holds it like any other.
  it('is held only for the body the editor still shows, by any Notes form', async () => {
    const page = await mountCodeMirror(crlf, { title: 'T' });
    page.form.__creatorCrateNotesEditor.holdExactWrite('something else');
    expect(page.form.__creatorCrateNotesEditor.outstandingExactWrite()).toBeNull();
    page.form.__creatorCrateNotesEditor.holdExactWrite(null);
    expect(page.form.__creatorCrateNotesEditor.outstandingExactWrite()).toBeNull();

    const undeclared = await mountCodeMirror('a\r\nb');
    undeclared.form.__creatorCrateNotesEditor.holdExactWrite('a\nb');
    expect(undeclared.form.__creatorCrateNotesEditor.outstandingExactWrite()).toBe('a\nb');
    expect(readNoteDialogDraft(undeclared.form)).toHaveProperty('contentExact', true);
  });

  it('a submission record made while owed carries the exact body, and is judged exactly', async () => {
    const page = await owed();
    const submission = describeNoteDialogSubmission(page.form, page.entries({ inSubmission: false }));
    expect(submission).toMatchObject({ contentIncluded: true, content: lfBody, draft: { contentExact: true } });
    const read = { title: 'T', content: crlf, projectIds: [], assetIds: [], assets: [] };
    expect(noteDialogSubmissionSaved(submission, read)).toBe(false);
    expect(noteDialogSubmissionSaved(submission, { ...read, content: lfBody })).toBe(true);
  });
});

describe('WP02-F2 A: changes since a request captured its draft', () => {
  it('tells body and other fields apart, exactly', async () => {
    const page = await mountCodeMirror('old\r\n', { title: 'T' });
    page.editor.type('old\nsent');
    const submission = describeNoteDialogSubmission(page.form, page.entries({ inSubmission: false }));
    expect(noteDialogChangedSince(page.form, submission)).toEqual({ body: false, fields: false });
    page.editor.type('old\n');
    expect(noteDialogChangedSince(page.form, submission)).toEqual({ body: true, fields: false });
    page.editor.type('old\nsent');
    page.titleInput.value = 'Newer';
    expect(noteDialogChangedSince(page.form, submission)).toEqual({ body: false, fields: true });
    expect(noteDialogChangedSince(page.form, null)).toEqual({ body: false, fields: false });
  });
});

// WP02-F3 (B), replacing WP02-F2 D's native entry-list shaping: a
// source-preserving editor has its native submission refused by the host
// (app-dialogs.js refusesNativeSubmit, chapter-dialogs.js), so it installs no
// formdata listener at all and no FormData of the form is ever shaped.
describe('WP02-F3 B: a source-preserving editor is never submitted natively', () => {
  const formdataListeners = (page) => page.listeners.filter((listener) => listener.type === 'formdata');
  const read = (page) => page.entries({ inSubmission: false }).get('content');
  const runSubmitListeners = (page) => page.listeners
    .filter((listener) => listener.type === 'submit')
    .forEach((listener) => listener.handler({}));

  it('asks to be refused, and leaves every ordinary FormData whole, read after read', async () => {
    const page = await mountCodeMirror('a\r\nb\n', { title: 'T' });
    const editor = page.form.__creatorCrateNotesEditor;
    expect(editor.refusesNativeSubmission).toBe(true);
    expect(editor).not.toHaveProperty('submitNatively');
    // The editor's submit listener syncing the textarea runs, then reads follow.
    runSubmitListeners(page);
    expect([read(page), read(page)]).toEqual(['a\nb\n', 'a\nb\n']);
    expect(formdataListeners(page)).toHaveLength(0);
    page.editor.type('a\nb\nedited');
    runSubmitListeners(page);
    expect([read(page), read(page)]).toEqual(['a\nb\nedited', 'a\nb\nedited']);
    expect(formdataListeners(page)).toHaveLength(0);
  });

  it('an owed exact write and an unresolved one are untouched by a refused attempt', async () => {
    const page = await mountCodeMirror('a\r\nb\n', { title: 'T' });
    const editor = page.form.__creatorCrateNotesEditor;
    page.editor.type('a\nb\n');
    editor.holdExactWrite('a\nb\n');
    editor.holdUnresolvedWrite('a\nb\n');
    runSubmitListeners(page);
    expect(editor.outstandingExactWrite()).toBe('a\nb\n');
    expect(noteDialogIsDirty(page.form, readNoteDialogBaseline(page.form))).toBe(true);
    expect(page.submit().get('content')).toBe('a\nb\n');
    expect(formdataListeners(page)).toHaveLength(0);
  });
});

const lfEqual = (a, b) => normalizeMarkdownLineEndings(a) === normalizeMarkdownLineEndings(b);

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));

describe('WP02 POST /notes/:id persists exact source through the real HTTP path', () => {
  let tmpDir;
  let db;
  let app;
  let agent;
  let csrfToken;
  let chapter;

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-notes-source-'));
    const projectsRoot = path.join(tmpDir, 'projects');
    const appDataRoot = path.join(tmpDir, 'app');
    fs.mkdirSync(projectsRoot);
    fs.mkdirSync(appDataRoot);
    db = openDatabase(path.join(tmpDir, 'test.db'));
    runMigrations(db, MIGRATIONS_DIR);
    const { csrfPepper } = ensureAuthEnablement(appDataRoot);
    app = createApp({ appName: 'CreatorCrate', db, projectsRoot }, { appDataRoot, authState: { csrfPepper } });
    ({ agent, csrfToken } = await getDisabledModeCsrf(app, appDataRoot));
    const book = app.locals.bookService.createBook({ title: 'Source Book' });
    chapter = app.locals.chapterService.createChapter({ bookId: book.id, title: 'Source Chapter' });
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  const createPage = (content, title = 'Source Page') => app.locals.noteService.createNote({ chapterId: chapter.id, title, content });
  const stored = (note) => app.locals.noteService.getNote(note.id).content;
  const postBody = (note, body, accept = 'application/json') => agent.post(`/notes/${note.id}`)
    .set('Accept', accept).type('form').send(body.toString());
  const editDialogBaselineJson = (html) => html
    .match(/<dialog\b[^>]*id="note-edit-dialog"[\s\S]*?<script type="application\/json" data-note-dialog-baseline>([\s\S]*?)<\/script>/)?.[1];

  it.each(FIXTURE_ENTRIES)('%s: the rendered baseline carries the exact source, safely', async (_name, source) => {
    const note = createPage(source);
    const response = await agent.get(`/notes/${note.id}`).expect(200);
    const json = editDialogBaselineJson(response.text);
    expect(json).toBeTypeOf('string');
    // Nothing in it can end its script element or carries a raw line break.
    expect(json).not.toMatch(/<|\r|\n/);
    expect(escaped(JSON.parse(json).content)).toBe(escaped(source));
    // A client form reading that same JSON holds the same source.
    expect(escaped(readAuthoritativeMarkdown({ querySelector: () => ({ textContent: json }) }))).toBe(escaped(source));
  });

  it.each(FIXTURE_ENTRIES)('%s: a title-only save built by the CodeMirror adapter keeps the stored source exactly', async (_name, source) => {
    const note = createPage(source);
    const page = await mountCodeMirror(source, { title: 'Source Page' });
    page.titleInput.value = 'Renamed Page';
    const payload = page.submit();
    payload.set('_csrf', csrfToken);
    const response = await postBody(note, payload).expect(200);
    expect(response.body.status).toBe('success');
    expect(escaped(stored(note))).toBe(escaped(source));
    expect(app.locals.noteService.getNote(note.id).title).toBe('Renamed Page');
    // The saved baseline answered is the exact source, for the next save.
    expect(escaped(response.body.values.content)).toBe(escaped(source));
    // The revision of the previous version holds the same exact source.
    const [revision] = app.locals.noteService.listNoteRevisions(note.id);
    expect(escaped(app.locals.noteService.getNoteRevision(note.id, revision.id).content)).toBe(escaped(source));
  });

  it('an unchanged save with nothing else changed writes no revision', async () => {
    const source = SOURCE_FIXTURES['C mixed CRLF, LF and CR'];
    const note = createPage(source);
    const page = await mountCodeMirror(source, { title: 'Source Page' });
    const payload = page.submit();
    payload.set('_csrf', csrfToken);
    await postBody(note, payload).expect(200);
    expect(escaped(stored(note))).toBe(escaped(source));
    expect(app.locals.noteService.listNoteRevisions(note.id)).toHaveLength(0);
  });

  it('an intentional edit is stored exactly as sent, with LF, whitespace untouched', async () => {
    const source = SOURCE_FIXTURES['J fenced code indentation'];
    const note = createPage(source);
    const page = await mountCodeMirror(source, { title: 'Source Page' });
    const edited = `\n\n${normalizeMarkdownLineEndings(source)}\tafter  \n\n\n`;
    page.editor.type(edited);
    const payload = page.submit();
    payload.set('_csrf', csrfToken);
    const response = await postBody(note, payload).expect(200);
    expect(escaped(stored(note))).toBe(escaped(edited));
    expect(escaped(response.body.values.content)).toBe(escaped(edited));
    // Then unchanged against that new baseline: the next save keeps it.
    setNoteDialogBaseline(page.form, response.body.values);
    page.titleInput.value = 'Second save';
    const next = page.submit();
    expect(next.has('content')).toBe(false);
    next.set('_csrf', csrfToken);
    await postBody(note, next).expect(200);
    expect(escaped(stored(note))).toBe(escaped(edited));
  });

  it('an empty body may be saved where the source was not empty, and kept when it was', async () => {
    const note = createPage('Text\r\n');
    const page = await mountCodeMirror('Text\r\n', { title: 'Source Page' });
    page.editor.type('');
    const payload = page.submit();
    expect(payload.get('content')).toBe('');
    payload.set('_csrf', csrfToken);
    await postBody(note, payload).expect(200);
    expect(stored(note)).toBe('');

    const empty = createPage('');
    const emptyPage = await mountCodeMirror('', { title: 'Source Page' });
    emptyPage.titleInput.value = 'Renamed empty';
    const kept = emptyPage.submit();
    expect(kept.has('content')).toBe(false);
    kept.set('_csrf', csrfToken);
    await postBody(empty, kept).expect(200);
    expect(stored(empty)).toBe('');
  });

  it('a refused save (JSON) changes nothing, and the retry keeps the exact source', async () => {
    const source = SOURCE_FIXTURES['E trailing blank lines'];
    const note = createPage(source);
    const page = await mountCodeMirror(source, { title: 'Source Page' });
    page.titleInput.value = '   ';
    const refused = page.submit();
    refused.set('_csrf', csrfToken);
    const response = await postBody(note, refused).expect(422);
    expect(response.body.code).toBe('VALIDATION');
    expect(response.body).not.toHaveProperty('values');
    expect(escaped(stored(note))).toBe(escaped(source));
    expect(app.locals.noteService.listNoteRevisions(note.id)).toHaveLength(0);
    // The draft and its baseline are as they were.
    expect(escaped(readAuthoritativeMarkdown(page.form))).toBe(escaped(source));
    page.titleInput.value = 'Fixed';
    const retry = page.submit();
    retry.set('_csrf', csrfToken);
    await postBody(note, retry).expect(200);
    expect(escaped(stored(note))).toBe(escaped(source));
  });

  it('a refused native save without a body shows the saved source again, not an empty one', async () => {
    const source = SOURCE_FIXTURES['D leading blank lines'];
    const note = createPage(source);
    const response = await postBody(note, new URLSearchParams({ _csrf: csrfToken, title: '' }), 'text/html').expect(422);
    expect(escaped(JSON.parse(editDialogBaselineJson(response.text)).content)).toBe(escaped(source));
    // The textarea holds the saved source (escaped). WP04A-4: a source that
    // starts with a line break is written after one extra newline, which the
    // HTML parser drops, so the parsed textarea keeps every leading blank line.
    const textarea = response.text.match(/<textarea id="content"[^>]*>([\s\S]*?)<\/textarea>/)?.[1];
    expect(escaped(textarea)).toBe(escaped(`\n${source}`));
    expect(escaped(stored(note))).toBe(escaped(source));
  });

  // What the read after an unconfirmed save installs (chapter-dialogs.js
  // installPageEditorState → adoptPageBaseline), with the same helpers in the
  // same order. The real lifecycle is verified in the browser spec.
  const readBaseline = async (note) => JSON.parse(editDialogBaselineJson((await agent.get(`/notes/${note.id}`).expect(200)).text));
  // `sent` (WP02-F2 A): the request this read settles, whose captured draft
  // tells a newer local edit apart; `unconfirmed` holds its exact body as an
  // outstanding write first (showUnconfirmed).
  const adopt = (page, baseline, { sent = null } = {}) => {
    const previous = readNoteDialogBaseline(page.form);
    const since = noteDialogChangedSince(page.form, sent);
    const draftHeld = since.body || since.fields || noteDialogIsDirty(page.form, previous);
    const bodyHeld = since.body || noteDialogBodyIsDraft(page.form, previous);
    page.form.__creatorCrateNotesEditor.fulfilExactWrite(baseline.content);
    // WP02-F3 (A): an installed read settles every unresolved write.
    page.form.__creatorCrateNotesEditor.settleUnresolvedWrites();
    setNoteDialogBaseline(page.form, baseline);
    expect(draftHeld || !noteDialogIsDirty(page.form, baseline)).toBe(true);
    if (!bodyHeld && noteDialogBodyIsDraft(page.form, baseline)) resetNoteDialogBody(page.form, baseline);
  };
  const unconfirmed = (page, submission) => {
    if (!submission.contentIncluded) return;
    page.form.__creatorCrateNotesEditor.holdExactWrite(submission.content);
    // WP02-F3 (A): and it stays unresolved until a read installs or a save confirms.
    page.form.__creatorCrateNotesEditor.holdUnresolvedWrite(submission.content);
  };
  // A confirmed save (chapter-dialogs.js onSuccessfulSubmit, then onSaved).
  const confirmed = (page, sent) => {
    const editor = page.form.__creatorCrateNotesEditor;
    if (sent.submission.contentIncluded) editor.fulfilExactWrite(sent.submission.content);
    editor.settleUnresolvedWrites();
    setNoteDialogBaseline(page.form, sent.response.body.values);
  };
  const dirtyNow = (page) => noteDialogIsDirty(page.form, readNoteDialogBaseline(page.form));
  const send = async (note, page) => {
    const list = page.entries({ inSubmission: false });
    const submission = describeNoteDialogSubmission(page.form, list);
    const body = new URLSearchParams(list);
    body.set('_csrf', csrfToken);
    return { submission, body, response: await postBody(note, body) };
  };

  it('F1: a title-only save whose answer is lost, over a concurrent body edit, is retried without overwriting it', async () => {
    const note = createPage('old\r\n', 'T');
    const page = await mountCodeMirror('old\r\n', { title: 'T' });
    page.titleInput.value = 'Renamed';
    const first = await send(note, page);
    expect(first.body.has('content')).toBe(false);
    expect(first.submission.contentIncluded).toBe(false);
    // Committed; its answer is dropped. Another client then replaces the body.
    app.locals.noteService.updateNote(note.id, { title: 'Renamed', content: '\r\nConcurrent edit  \r\n' });
    const read = await readBaseline(note);
    adopt(page, read);
    expect(escaped(readAuthoritativeMarkdown(page.form))).toBe(escaped('\r\nConcurrent edit  \r\n'));
    expect(escaped(page.editor.getMarkdown())).toBe(escaped('\nConcurrent edit  \n'));
    expect(noteDialogIsDirty(page.form, readNoteDialogBaseline(page.form))).toBe(false);
    expect(noteDialogSubmissionSaved(first.submission, readNoteDialogBaseline(page.form))).toBe(true);
    // Save again without touching the Markdown.
    const retry = await send(note, page);
    expect(retry.body.has('content')).toBe(false);
    expect(escaped(stored(note))).toBe(escaped('\r\nConcurrent edit  \r\n'));
    // A later intentional body edit is sent and stored exactly.
    page.editor.type('\nConcurrent edit  \nmine\n');
    const edit = await send(note, page);
    expect(edit.body.get('content')).toBe('\nConcurrent edit  \nmine\n');
    expect(escaped(stored(note))).toBe(escaped('\nConcurrent edit  \nmine\n'));
  });

  it('F1: a body edited while the read was pending stays as typed, and a newer title alone does not stop the body refresh', async () => {
    const note = createPage('old\r\n', 'T');
    const page = await mountCodeMirror('old\r\n', { title: 'T' });
    page.titleInput.value = 'Renamed';
    await send(note, page);
    app.locals.noteService.updateNote(note.id, { title: 'Renamed', content: 'concurrent\r\n' });
    // A newer title only: the body is still the saved one, so it is refreshed.
    page.titleInput.value = 'Newer';
    adopt(page, await readBaseline(note));
    expect(page.titleInput.value).toBe('Newer');
    expect(escaped(page.editor.getMarkdown())).toBe(escaped('concurrent\n'));
    // Then a body edit before the next read: kept, over a further concurrent body.
    page.editor.type('mine\n');
    app.locals.noteService.updateNote(note.id, { title: 'Renamed', content: 'again\r\n' });
    adopt(page, await readBaseline(note));
    expect(page.editor.getMarkdown()).toBe('mine\n');
    expect(noteDialogIsDirty(page.form, readNoteDialogBaseline(page.form))).toBe(true);
    const save = await send(note, page);
    expect(save.body.get('content')).toBe('mine\n');
    expect(stored(note)).toBe('mine\n');
  });

  it('F3: an included LF body never reaches the server; a CRLF write by another client is not its confirmation', async () => {
    const note = createPage('old', 'T');
    const page = await mountCodeMirror('old', { title: 'T' });
    page.editor.type('old\nnew\nlast');
    const list = page.entries({ inSubmission: false });
    const submission = describeNoteDialogSubmission(page.form, list);
    expect(submission).toMatchObject({ contentIncluded: true, content: 'old\nnew\nlast' });
    // Aborted before the server: nothing is posted. Another client writes CRLF.
    app.locals.noteService.updateNote(note.id, { title: 'T', content: 'old\r\nnew\r\nlast' });
    adopt(page, await readBaseline(note));
    expect(escaped(stored(note))).toBe(escaped('old\r\nnew\r\nlast'));
    expect(noteDialogSubmissionSaved(submission, readNoteDialogBaseline(page.form))).toBe(false);
    // The draft is kept (it is the LF form of what is saved, so it reads as clean).
    expect(page.editor.getMarkdown()).toBe('old\nnew\nlast');
    // An exact match does confirm it.
    await postBody(note, new URLSearchParams({ _csrf: csrfToken, title: 'T', content: 'old\nnew\nlast' })).expect(200);
    expect(stored(note)).toBe('old\nnew\nlast');
    expect(noteDialogSubmissionSaved(submission, await readBaseline(note))).toBe(true);
  });

  it('F2 A: an Undo made while the read is pending survives a committed write, and the next save sends it', async () => {
    const note = createPage('old\r\n', 'T');
    const page = await mountCodeMirror('old\r\n', { title: 'T' });
    page.editor.type('old\nsent');
    const first = await send(note, page);
    expect(first.body.get('content')).toBe('old\nsent');
    expect(stored(note)).toBe('old\nsent');
    // Its answer is lost: the write is owed, then the user undoes it.
    unconfirmed(page, first.submission);
    page.editor.type('old\n');
    adopt(page, await readBaseline(note), { sent: first.submission });
    expect(noteDialogSubmissionSaved(first.submission, readNoteDialogBaseline(page.form))).toBe(true);
    expect(escaped(readAuthoritativeMarkdown(page.form))).toBe(escaped('old\nsent'));
    expect(escaped(page.editor.getMarkdown())).toBe(escaped('old\n'));
    expect(page.form.__creatorCrateNotesEditor.outstandingExactWrite()).toBeNull();
    expect(noteDialogIsDirty(page.form, readNoteDialogBaseline(page.form))).toBe(true);
    const retry = await send(note, page);
    expect(retry.body.get('content')).toBe('old\n');
    expect(escaped(stored(note))).toBe(escaped('old\n'));

    // Without the request's captured draft, the same Undo reads as untouched
    // against the old baseline and would be replaced: the reported defect.
    page.editor.type('old\nagain');
    setNoteDialogBaseline(page.form, { ...readNoteDialogBaseline(page.form), content: 'old\r\n' });
    const second = await send(note, page);
    page.editor.type('old\n');
    const since = noteDialogChangedSince(page.form, second.submission);
    expect(since).toEqual({ body: true, fields: false });
    expect(noteDialogBodyIsDraft(page.form, readNoteDialogBaseline(page.form))).toBe(false);
  });

  it('F2 A: a newer title-only edit keeps the body refresh of an omitted body; a newer body edit is kept', async () => {
    const note = createPage('old\r\n', 'T');
    const page = await mountCodeMirror('old\r\n', { title: 'T' });
    page.titleInput.value = 'Sent';
    const first = await send(note, page);
    expect(first.body.has('content')).toBe(false);
    app.locals.noteService.updateNote(note.id, { content: 'concurrent\r\n' });
    // The title is put back to the old saved one while the read is pending.
    page.titleInput.value = 'T';
    adopt(page, await readBaseline(note), { sent: first.submission });
    expect(page.titleInput.value).toBe('T');
    expect(escaped(page.editor.getMarkdown())).toBe(escaped('concurrent\n'));
    expect(noteDialogIsDirty(page.form, readNoteDialogBaseline(page.form))).toBe(true);
    const retry = await send(note, page);
    expect(retry.body.has('content')).toBe(false);
    expect(retry.body.get('title')).toBe('T');
    expect(escaped(stored(note))).toBe(escaped('concurrent\r\n'));

    page.titleInput.value = 'Again';
    const third = await send(note, page);
    app.locals.noteService.updateNote(note.id, { content: 'other\r\n' });
    page.editor.type('concurrent\nmine');
    adopt(page, await readBaseline(note), { sent: third.submission });
    expect(page.editor.getMarkdown()).toBe('concurrent\nmine');
    expect((await send(note, page)).body.get('content')).toBe('concurrent\nmine');
    expect(stored(note)).toBe('concurrent\nmine');
  });

  it.each([
    ['LF against CRLF (the reported case)', 'old\r\nnew\r\nlast'],
    ['LF against mixed endings', 'old\r\nnew\rlast'],
  ])('F2 B: an unconfirmed exact write stays owed over an equivalent source (%s), and the unchanged retry stores it', async (_name, concurrent) => {
    const note = createPage('old', 'T');
    const page = await mountCodeMirror('old', { title: 'T' });
    page.editor.type('old\nnew\nlast');
    const list = page.entries({ inSubmission: false });
    const submission = describeNoteDialogSubmission(page.form, list);
    // Aborted before the server; another client writes the equivalent source.
    unconfirmed(page, submission);
    app.locals.noteService.updateNote(note.id, { title: 'T', content: concurrent });
    adopt(page, await readBaseline(note), { sent: submission });
    expect(noteDialogSubmissionSaved(submission, readNoteDialogBaseline(page.form))).toBe(false);
    const editor = page.form.__creatorCrateNotesEditor;
    expect(editor.outstandingExactWrite()).toBe('old\nnew\nlast');
    expect(editor.bodyUnchanged()).toBe(false);
    expect(noteDialogIsDirty(page.form, readNoteDialogBaseline(page.form))).toBe(true);
    expect(readNoteDialogDraft(page.form)).toMatchObject({ contentExact: true });
    // A retry that fails again: still included, still owed.
    const failed = describeNoteDialogSubmission(page.form, page.entries({ inSubmission: false }));
    expect(failed).toMatchObject({ contentIncluded: true, content: 'old\nnew\nlast' });
    unconfirmed(page, failed);
    expect(editor.outstandingExactWrite()).toBe('old\nnew\nlast');
    // The retry that reaches the server stores it exactly; its confirmed read fulfils it.
    const retry = await send(note, page);
    expect(retry.response.status).toBe(200);
    expect(retry.body.get('content')).toBe('old\nnew\nlast');
    expect(stored(note)).toBe('old\nnew\nlast');
    editor.fulfilExactWrite(retry.response.body.values.content);
    expect(editor.outstandingExactWrite()).toBeNull();
    setNoteDialogBaseline(page.form, retry.response.body.values);
    expect(noteDialogIsDirty(page.form, readNoteDialogBaseline(page.form))).toBe(false);
    expect((await send(note, page)).body.has('content')).toBe(false);
  });

  // WP02-F3 (A): the Undo of a committed write whose answer was lost, made and
  // retried before any read has installed the source the server now holds.
  async function lostSave(note, page, body) {
    page.editor.type(body);
    const sent = await send(note, page);
    expect(sent.body.get('content')).toBe(body);
    unconfirmed(page, sent.submission);
    return sent;
  }

  it.each([
    ['A: the reconciliation read is still pending'],
    ['B: the reconciliation read failed'],
  ])('F3 A %s: an Undo to the old saved body stays dirty, the retry sends it, and SQLite holds it', async () => {
    const note = createPage('old\r\n', 'T');
    const page = await mountCodeMirror('old\r\n', { title: 'T' });
    await lostSave(note, page, 'old\nsent');
    expect(stored(note)).toBe('old\nsent');
    // No read installs (held, or failed: neither adopts). The user undoes.
    page.editor.type('old\n');
    const editor = page.form.__creatorCrateNotesEditor;
    expect(escaped(readAuthoritativeMarkdown(page.form))).toBe(escaped('old\r\n'));
    expect(editor.outstandingExactWrite()).toBeNull();
    expect(editor.bodyUnresolved()).toBe(true);
    expect(editor.bodyUnchanged()).toBe(false);
    expect(dirtyNow(page)).toBe(true);
    expect(noteDialogBodyIsDraft(page.form, readNoteDialogBaseline(page.form))).toBe(true);
    expect(readNoteDialogDraft(page.form)).toMatchObject({ contentUnresolved: true, contentExact: true });
    const retry = await send(note, page);
    expect(retry.submission).toMatchObject({ contentIncluded: true, content: 'old\n' });
    expect(retry.body.get('content')).toBe('old\n');
    expect(retry.response.status).toBe(200);
    expect(escaped(stored(note))).toBe(escaped('old\n'));
    // The committed lost write is kept as a revision.
    const revisions = app.locals.noteService.listNoteRevisions(note.id);
    expect(revisions.map((revision) => app.locals.noteService.getNoteRevision(note.id, revision.id).content))
      .toContain('old\nsent');
    confirmed(page, retry);
    expect(editor.bodyUnresolved()).toBe(false);
    expect(dirtyNow(page)).toBe(false);
    expect((await send(note, page)).body.has('content')).toBe(false);
  });

  it('F3 A C: a retry that fails before dispatch keeps the newer body owed; the next one stores it', async () => {
    const note = createPage('old\r\n', 'T');
    const page = await mountCodeMirror('old\r\n', { title: 'T' });
    await lostSave(note, page, 'old\nsent');
    page.editor.type('old\n');
    // Built, never issued (onUndispatchedSubmit): no record, nothing settled.
    const undispatched = describeNoteDialogSubmission(page.form, page.entries({ inSubmission: false }));
    expect(undispatched).toMatchObject({ contentIncluded: true, content: 'old\n' });
    expect(page.form.__creatorCrateNotesEditor.bodyUnresolved()).toBe(true);
    expect(dirtyNow(page)).toBe(true);
    const retry = await send(note, page);
    expect(retry.body.get('content')).toBe('old\n');
    expect(escaped(stored(note))).toBe(escaped('old\n'));
  });

  it('F3 A D: a newer substantive edit made before the read installs is the body sent', async () => {
    const note = createPage('old\r\n', 'T');
    const page = await mountCodeMirror('old\r\n', { title: 'T' });
    await lostSave(note, page, 'old\nsent');
    page.editor.type('old\nnewer');
    const retry = await send(note, page);
    expect(retry.body.get('content')).toBe('old\nnewer');
    expect(stored(note)).toBe('old\nnewer');
  });

  it('F3 A E/F: repeated lost saves stay unresolved together; only an installed read settles them', async () => {
    // An LF note: the Undo equals the saved source exactly, the strictest case.
    const note = createPage('old\n', 'T');
    const page = await mountCodeMirror('old\n', { title: 'T' });
    const editor = page.form.__creatorCrateNotesEditor;
    await lostSave(note, page, 'old\nsent');
    page.editor.type('old\n');
    expect(dirtyNow(page)).toBe(true);
    // The retry is dispatched but never reaches the server, and its answer is
    // lost too: the server may hold either earlier write.
    const second = describeNoteDialogSubmission(page.form, page.entries({ inSubmission: false }));
    expect(second).toMatchObject({ contentIncluded: true, content: 'old\n' });
    unconfirmed(page, second);
    expect(editor.outstandingExactWrite()).toBe('old\n');
    // Exactly the saved source and the latest write, but not the first one.
    expect(editor.bodyUnresolved()).toBe(true);
    expect(dirtyNow(page)).toBe(true);
    // An earlier read superseded by the retry never installs (the browser spec
    // shows it); the newest one does, and judges by what the server holds.
    adopt(page, await readBaseline(note), { sent: second });
    expect(editor.bodyUnresolved()).toBe(false);
    expect(escaped(readAuthoritativeMarkdown(page.form))).toBe(escaped('old\nsent'));
    expect(page.editor.getMarkdown()).toBe('old\n');
    expect(dirtyNow(page)).toBe(true);
    const retry = await send(note, page);
    expect(retry.body.get('content')).toBe('old\n');
    expect(stored(note)).toBe('old\n');
  });

  it('F3 A: a body exactly every unresolved write and the saved source is clean, and sends nothing', async () => {
    const page = await mountCodeMirror('same\n', { title: 'T' });
    const editor = page.form.__creatorCrateNotesEditor;
    editor.holdUnresolvedWrite('same\n');
    expect(editor.bodyUnresolved()).toBe(false);
    expect(dirtyNow(page)).toBe(false);
    expect(page.submit().has('content')).toBe(false);
    // In its LF form only, it is a draft: the comparison is exact while unresolved.
    setNoteDialogBaseline(page.form, { title: 'T', content: 'same\r\n', projectIds: [], assetIds: [], assets: [] });
    expect(dirtyNow(page)).toBe(true);
    expect(page.submit().get('content')).toBe('same\n');
  });

  it('F3 A H: Discard ends the unresolved write; the pending read then shows the saved Page', async () => {
    const note = createPage('old\r\n', 'T');
    const page = await mountCodeMirror('old\r\n', { title: 'T' });
    const editor = page.form.__creatorCrateNotesEditor;
    await lostSave(note, page, 'old\nsent');
    page.editor.type('old\n');
    expect(dirtyNow(page)).toBe(true);
    editor.resetMarkdown(readNoteDialogBaseline(page.form).content);
    expect(editor.bodyUnresolved()).toBe(false);
    expect(editor.outstandingExactWrite()).toBeNull();
    expect(dirtyNow(page)).toBe(false);
    // Closed: the read is no longer awaited for this request (onClose). With no
    // draft held, adoptPageBaseline resets the form to what it read.
    expect(noteDialogIsDirty(page.form, readNoteDialogBaseline(page.form))).toBe(false);
    const read = await readBaseline(note);
    editor.fulfilExactWrite(read.content);
    editor.settleUnresolvedWrites();
    setNoteDialogBaseline(page.form, read);
    expect(noteDialogIsDirty(page.form, read)).toBe(true);
    resetNoteDialogBody(page.form, read);
    expect(escaped(page.editor.getMarkdown())).toBe(escaped('old\nsent'));
    expect(dirtyNow(page)).toBe(false);
    expect(stored(note)).toBe('old\nsent');

    const gone = await mountCodeMirror('old\r\n', { title: 'T' });
    gone.form.__creatorCrateNotesEditor.holdUnresolvedWrite('x');
    gone.form.__creatorCrateNotesEditor.destroy();
    expect(gone.form.__creatorCrateNotesEditor.bodyUnresolved()).toBe(false);
  });

  it('F3 A I: a lost title-only save holds nothing unresolved, and its retry still omits the body', async () => {
    const note = createPage('old\r\n', 'T');
    const page = await mountCodeMirror('old\r\n', { title: 'T' });
    page.titleInput.value = 'Renamed';
    const first = await send(note, page);
    expect(first.body.has('content')).toBe(false);
    unconfirmed(page, first.submission);
    expect(page.form.__creatorCrateNotesEditor.bodyUnresolved()).toBe(false);
    app.locals.noteService.updateNote(note.id, { content: 'concurrent\r\n' });
    const retry = await send(note, page);
    expect(retry.body.has('content')).toBe(false);
    expect(escaped(stored(note))).toBe(escaped('concurrent\r\n'));
  });

  // WP04B: the Toast UI form that never held one is gone; a form that
  // declares no engine is CodeMirror's, holds a string write and ignores
  // anything else.
  it('F3 A: a form that declares no engine holds an unresolved write like any CodeMirror form', async () => {
    const undeclared = await mountCodeMirror('a\r\nb');
    undeclared.form.__creatorCrateNotesEditor.holdUnresolvedWrite(null);
    expect(undeclared.form.__creatorCrateNotesEditor.bodyUnresolved()).toBe(false);
    expect(readNoteDialogDraft(undeclared.form)).not.toHaveProperty('contentUnresolved');
    undeclared.form.__creatorCrateNotesEditor.holdUnresolvedWrite('other');
    expect(undeclared.form.__creatorCrateNotesEditor.bodyUnresolved()).toBe(true);
    expect(readNoteDialogDraft(undeclared.form)).toMatchObject({ contentUnresolved: true, contentExact: true });
  });

  it('a submitted body is stored exactly, CR included: URL encoding itself loses nothing', async () => {
    const note = createPage('old');
    const source = SOURCE_FIXTURES['C mixed CRLF, LF and CR'];
    await postBody(note, new URLSearchParams({ _csrf: csrfToken, title: 'T', content: source })).expect(200);
    expect(escaped(stored(note))).toBe(escaped(source));
  });
});
