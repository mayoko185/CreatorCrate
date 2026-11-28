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
import { textareaRenderOf } from '../src/static/client/notes-markdown-source.js';
import { keyedNotesPost } from './helpers/keyed-notes-post.js';

// Notes Editor WP04A-1: the CodeMirror rollout's shared integration. A Notes
// form declares the editor it is written with (notes/form.njk
// data-notes-editor-engine); the adapter mounts each form with its own engine,
// loading each engine once; and (WP04A-1-F1) every migrated CodeMirror form,
// Page Detail's included, has its native submission refused by its host.

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const settle = () => new Promise((resolve) => { setTimeout(resolve, 0); });

function makeForm(authoritative, { engine = null, title = 'Page', newContent = false } = {}) {
  const textarea = { name: 'content', value: textareaRenderOf(authoritative), hidden: false, disabled: false, setAttribute() {} };
  const titleInput = { value: title };
  const baselineNode = {
    textContent: JSON.stringify({ title, content: authoritative, projectIds: [], assetIds: [], assets: [] }),
  };
  const host = {};
  const listeners = [];
  const form = {
    dataset: {},
    isConnected: true,
    getAttribute: (name) => (name === 'data-notes-editor-engine' ? engine : null),
    hasAttribute: (name) => name === 'data-notes-editor-new-content' && newContent,
    querySelector(selector) {
      if (selector === '[data-notes-editor-host]') return host;
      if (selector === '[data-notes-editor-source]') return textarea;
      if (selector === '[data-note-dialog-baseline]') return baselineNode;
      if (selector === '[name="title"]') return titleInput;
      return null;
    },
    querySelectorAll: () => [],
    addEventListener(type, handler) { listeners.push({ type, handler }); },
  };
  return { form, textarea, titleInput, listeners };
}

// WP04B: CodeMirror is the only engine; the loader is asked for it alone.
function makeLoaders() {
  const calls = [];
  const created = { codemirror: [] };
  const codeMirrorFactory = (target) => {
    let state = EditorState.create({ doc: target.textarea.value });
    const editor = {
      getMarkdown: () => state.doc.toString(),
      setMarkdown(value) { state = EditorState.create({ doc: String(value ?? '') }); },
      type(value) { state = EditorState.create({ doc: value }); },
      destroy() {},
    };
    created.codemirror.push(editor);
    return editor;
  };
  const load = (engineName) => {
    calls.push(engineName);
    return codeMirrorFactory;
  };
  return { calls, created, load };
}

// WP04B: the legacy Toast UI engine is gone. Every Notes form, whatever it
// declares, is mounted with CodeMirror, loaded once for all of them.
describe('WP04A-1 / WP04B: every Notes form is mounted with CodeMirror', () => {
  it('mounts declared and undeclared forms from one bootstrap call, CodeMirror loaded once', async () => {
    const declared = makeForm('a\r\nb', { engine: 'codemirror' });
    const declaredTwo = makeForm('c', { engine: 'codemirror' });
    const plain = makeForm('d\r\ne');
    const loaders = makeLoaders();
    const scope = { querySelectorAll: () => [declared.form, plain.form, declaredTwo.form] };
    expect(enhanceNotesEditor(scope, { loadEditor: loaders.load })).toBe(3);
    await settle();
    expect(loaders.calls).toEqual(['codemirror']);
    expect(loaders.created.codemirror).toHaveLength(3);
    [declared, declaredTwo, plain].forEach((made) => {
      expect(made.form.__creatorCrateNotesEditor.preservesSource).toBe(true);
      expect(made.form.__creatorCrateNotesEditor.refusesNativeSubmission).toBe(true);
      expect(made.textarea.hidden).toBe(true);
    });
    // Each textarea holds the whole LF source before mounting.
    expect(declared.textarea.value).toBe('a\nb');
    expect(plain.textarea.value).toBe('d\ne');
    expect(declared.form.__creatorCrateNotesEditor.bodyUnchanged()).toBe(true);
    expect(plain.form.__creatorCrateNotesEditor.bodyUnchanged()).toBe(true);
    // A second enhancement mounts nothing again.
    enhanceNotesEditor(scope, { loadEditor: loaders.load });
    await settle();
    expect(loaders.calls).toEqual(['codemirror']);
    expect(loaders.created.codemirror).toHaveLength(3);
  });

  it('mounts a form declaring the retired Toast UI engine, or an unknown one, with CodeMirror', async () => {
    const declaredToast = makeForm('x', { engine: 'toastui' });
    const unknown = makeForm('y', { engine: 'cherry' });
    const loaders = makeLoaders();
    enhanceNotesEditor({ querySelectorAll: () => [declaredToast.form, unknown.form] }, { loadEditor: loaders.load });
    await settle();
    expect(declaredToast.form.__creatorCrateNotesEditor.preservesSource).toBe(true);
    expect(unknown.form.__creatorCrateNotesEditor.preservesSource).toBe(true);
    expect(loaders.calls).toEqual(['codemirror']);
    expect(loaders.created.codemirror).toHaveLength(2);
  });

  it('a failed CodeMirror load leaves every form its textarea and tries no other editor', async () => {
    const declared = makeForm('a\r\n', { engine: 'codemirror' });
    const plain = makeForm('b');
    const calls = [];
    const warnings = [];
    const warn = globalThis.console.warn;
    globalThis.console.warn = (...args) => { warnings.push(args); };
    try {
      enhanceNotesEditor({ querySelectorAll: () => [declared.form, plain.form] }, {
        loadEditor: (engineName) => { calls.push(engineName); return Promise.reject(new Error('blocked')); },
      });
      await settle();
    } finally {
      globalThis.console.warn = warn;
    }
    expect(calls).toEqual(['codemirror']);
    expect(warnings).toHaveLength(1);
    // Each form keeps its visible textarea, holding the whole source, and still
    // refuses native submission (no qualified submission safety is bypassed).
    [declared, plain].forEach((made) => {
      expect(made.textarea.hidden).toBe(false);
      expect(made.listeners).toHaveLength(0);
      expect(made.form.dataset.notesEditorBound).toBeUndefined();
      expect(made.form.__creatorCrateNotesEditor.refusesNativeSubmission).toBe(true);
    });
    expect(declared.textarea.value).toBe('a\n');
    expect(plain.textarea.value).toBe('b');
  });
});

describe('WP04A-1-F2 (A): an engine that resolves late builds only on forms still current', () => {
  // A form whose connection, host and containment can change while its engine
  // loads, as a Project Detail dialog removed or rebuilt in that time.
  function liveForm(authoritative, options) {
    const made = makeForm(authoritative, options);
    const state = { host: { isConnected: true }, contained: true };
    made.form.querySelector = ((original) => (selector) => (
      selector === '[data-notes-editor-host]' ? state.host : original(selector)
    ))(made.form.querySelector);
    made.form.contains = (node) => state.contained && node === state.host;
    return { ...made, state };
  }
  // One engine load per engine, released by the test: no timers.
  function heldLoaders() {
    const loaders = makeLoaders();
    const pending = {};
    const held = { calls: [], created: loaders.created };
    held.load = (engineName) => {
      held.calls.push(engineName);
      return new Promise((resolve) => { pending[engineName] = () => resolve(loaders.load(engineName)); });
    };
    held.release = async (engineName) => { pending[engineName](); await settle(); };
    return held;
  }
  const enhance = (forms, loaders, options = {}) => enhanceNotesEditor(
    { querySelectorAll: () => forms.map((made) => made.form) }, { loadEditor: loaders.load, ...options },
  );

  // WP04B: formerly the Toast UI create form; now a form that declares no
  // engine, mounted with CodeMirror.
  it('A1: builds no editor on an undeclared form removed before the load resolves', async () => {
    const create = liveForm('create');
    const loaders = heldLoaders();
    enhance([create], loaders);
    create.form.isConnected = false;
    await loaders.release('codemirror');
    expect(loaders.created.codemirror).toHaveLength(0);
    expect(create.textarea.hidden).toBe(false);
    expect(create.listeners).toHaveLength(0);
    expect(create.form.dataset.notesEditorBound).toBeUndefined();
    expect(create.form.__creatorCrateNotesEditor.getMarkdown()).toBe('create');
  });

  it('A2: builds no CodeMirror editor on a form removed before the load resolves', async () => {
    const edit = liveForm('edit\r\n', { engine: 'codemirror' });
    const loaders = heldLoaders();
    enhance([edit], loaders);
    edit.form.isConnected = false;
    await loaders.release('codemirror');
    expect(loaders.created.codemirror).toHaveLength(0);
    expect(edit.textarea.hidden).toBe(false);
    expect(edit.listeners).toHaveLength(0);
  });

  it('A3: builds nothing on a host replaced, removed or moved out of its form before the load resolves', async () => {
    const replaced = liveForm('r', { engine: 'codemirror' });
    const removed = liveForm('d', { engine: 'codemirror' });
    const moved = liveForm('m', { engine: 'codemirror' });
    const loaders = heldLoaders();
    enhance([replaced, removed, moved], loaders);
    replaced.state.host = { isConnected: true };
    removed.state.host.isConnected = false;
    moved.state.contained = false;
    await loaders.release('codemirror');
    expect(loaders.created.codemirror).toHaveLength(0);
    [replaced, removed, moved].forEach((made) => expect(made.textarea.hidden).toBe(false));
  });

  it('A4: initializes a connected form normally, a hidden one included', async () => {
    const persistent = liveForm('p\r\n', { engine: 'codemirror' });
    persistent.form.hidden = true;
    const loaders = heldLoaders();
    enhance([persistent], loaders);
    await loaders.release('codemirror');
    expect(loaders.created.codemirror).toHaveLength(1);
    expect(persistent.textarea.hidden).toBe(true);
    expect(persistent.form.dataset.notesEditorBound).toBe('true');
    expect(persistent.form.__creatorCrateNotesEditor.getMarkdown()).toBe('p\n');
  });

  it('A5: an obsolete form neither blocks nor cancels a replacement awaiting the same load', async () => {
    const obsolete = liveForm('old');
    const loaders = heldLoaders();
    enhance([obsolete], loaders);
    obsolete.form.isConnected = false;
    obsolete.form.__creatorCrateNotesEditor.destroy();
    const replacement = liveForm('new');
    enhance([replacement], loaders);
    // The shared load is not abandoned for the obsolete form.
    await loaders.release('codemirror');
    expect(loaders.created.codemirror.map((editor) => editor.getMarkdown())).toEqual(['new']);
    expect(replacement.textarea.hidden).toBe(true);
    expect(obsolete.textarea.hidden).toBe(false);
  });

  it('A6: forms awaiting one engine stay independently owned', async () => {
    const first = liveForm('first', { engine: 'codemirror' });
    const second = liveForm('second', { engine: 'codemirror' });
    const third = liveForm('third', { engine: 'codemirror' });
    const loaders = heldLoaders();
    enhance([first, second, third], loaders);
    second.form.isConnected = false;
    // The third form's controller is replaced by its host's release.
    third.form.__creatorCrateNotesEditor.destroy();
    await loaders.release('codemirror');
    expect(loaders.calls).toEqual(['codemirror']);
    expect(loaders.created.codemirror.map((editor) => editor.getMarkdown())).toEqual(['first']);
    expect(first.form.__creatorCrateNotesEditor.getMarkdown()).toBe('first');
    expect(second.textarea.hidden).toBe(false);
    expect(third.textarea.hidden).toBe(false);
  });

  it('A7: repeated enhancement, while loading and after, creates no duplicate editor', async () => {
    const edit = liveForm('once', { engine: 'codemirror' });
    const loaders = heldLoaders();
    enhance([edit], loaders);
    const controller = edit.form.__creatorCrateNotesEditor;
    enhance([edit], loaders);
    expect(edit.form.__creatorCrateNotesEditor).toBe(controller);
    await loaders.release('codemirror');
    enhance([edit], loaders);
    await settle();
    expect(loaders.created.codemirror).toHaveLength(1);
    expect(edit.listeners.filter((listener) => listener.type === 'submit')).toHaveLength(1);
  });

  it('A8: keeps a draft typed while the engine loads', async () => {
    const edit = liveForm('saved\r\n', { engine: 'codemirror' });
    const create = liveForm('');
    const loaders = heldLoaders();
    enhance([edit, create], loaders);
    edit.textarea.value = 'saved\ntyped while loading';
    create.textarea.value = 'new draft';
    // One CodeMirror load serves both forms.
    expect(loaders.calls).toEqual(['codemirror']);
    await loaders.release('codemirror');
    expect(edit.form.__creatorCrateNotesEditor.getMarkdown()).toBe('saved\ntyped while loading');
    expect(edit.form.__creatorCrateNotesEditor.bodyUnchanged()).toBe(false);
    expect(create.form.__creatorCrateNotesEditor.getMarkdown()).toBe('new draft');
  });
});

describe('WP04A-1-F1: a migrated CodeMirror form refuses native submission', () => {
  it('declares the refusal and offers no native shaping, whatever the body holds', async () => {
    const page = makeForm('line\r\nnext\r\n', { engine: 'codemirror' });
    const loaders = makeLoaders();
    enhanceNotesEditor({ querySelectorAll: () => [page.form] }, { loadEditor: loaders.load });
    await settle();
    const editor = page.form.__creatorCrateNotesEditor;
    expect(editor.refusesNativeSubmission).toBe(true);
    expect(editor).not.toHaveProperty('prepareNativeSubmission');
    // Unchanged, edited and explicitly emptied bodies are all refused alike;
    // the textarea is never disabled on their account.
    loaders.created.codemirror[0].type('');
    expect(editor.refusesNativeSubmission).toBe(true);
    expect(page.textarea.disabled).toBe(false);
  });

  // WP04B: the Toast UI form that submitted natively is gone; a form that
  // declares no engine is CodeMirror's and is refused alike.
  it('refuses an undeclared form’s native submission too', async () => {
    const page = makeForm('t');
    const loaders = makeLoaders();
    enhanceNotesEditor({ querySelectorAll: () => [page.form] }, { loadEditor: loaders.load });
    await settle();
    const editor = page.form.__creatorCrateNotesEditor;
    expect(editor.refusesNativeSubmission).toBe(true);
    expect(editor).not.toHaveProperty('prepareNativeSubmission');
    expect(page.textarea.disabled).toBe(false);
  });
});

describe('WP04A-2: a migrated New Page form sends its body exactly as written', () => {
  const entriesWith = (content) => new URLSearchParams({ title: 'New', content });
  const created = async (options = {}) => {
    const page = makeForm('', { engine: 'codemirror', newContent: true, title: '', ...options });
    const loaders = makeLoaders();
    enhanceNotesEditor({ querySelectorAll: () => [page.form] }, { loadEditor: loaders.load });
    await settle();
    return { ...page, editor: page.form.__creatorCrateNotesEditor, cm: loaders.created.codemirror[0] };
  };

  it('never leaves out an empty body equal to the blank creation baseline', async () => {
    const { editor } = await created();
    expect(editor.createsContent).toBe(true);
    expect(editor.bodyUnchanged()).toBe(true);
    const entries = entriesWith('');
    expect(editor.prepareSubmission(entries)).toEqual({ contentIncluded: true, content: '' });
    expect(entries.has('content')).toBe(true);
    expect(entries.get('content')).toBe('');
  });

  it('sends the editor’s exact LF source, whitespace and HTML-like text included', async () => {
    const { editor, cm } = await created();
    const source = '\n\n# Título 🌸\n\ttab\ntrailing  \n```js\n    indented();\n```\n<div>raw</div>\n\n';
    cm.type(source);
    // The textarea copy a browser would hold is not what is sent.
    const entries = entriesWith('stale textarea copy');
    expect(editor.prepareSubmission(entries)).toEqual({ contentIncluded: true, content: source });
    expect(entries.get('content')).toBe(source);
  });

  it('refuses native submission like every migrated CodeMirror form', async () => {
    const { editor, textarea } = await created();
    expect(editor.refusesNativeSubmission).toBe(true);
    expect(textarea.disabled).toBe(false);
  });

  it('leaves an Edit Page form’s unchanged-body omission as it was', async () => {
    const page = makeForm('kept\r\n', { engine: 'codemirror' });
    const loaders = makeLoaders();
    enhanceNotesEditor({ querySelectorAll: () => [page.form] }, { loadEditor: loaders.load });
    await settle();
    const editor = page.form.__creatorCrateNotesEditor;
    expect(editor.createsContent).toBe(false);
    const entries = entriesWith('kept\n');
    expect(editor.prepareSubmission(entries)).toEqual({ contentIncluded: false });
    expect(entries.has('content')).toBe(false);
  });

  // WP04B: formerly a Toast UI create form whose entry list was left as
  // built; an undeclared create form is CodeMirror's and sends its exact body.
  it('an undeclared create form sends the editor’s exact body like a declared one', async () => {
    const { editor, cm } = await created({ engine: null });
    expect(editor.createsContent).toBe(true);
    cm.type('as typed\n\ttrailing  \n');
    const entries = entriesWith('stale textarea copy');
    expect(editor.prepareSubmission(entries)).toEqual({ contentIncluded: true, content: 'as typed\n\ttrailing  \n' });
    expect(entries.get('content')).toBe('as typed\n\ttrailing  \n');
  });
});

// WP04A-4: every Notes form now declares CodeMirror, the standalone
// /notes/new and /notes/:id/edit forms and their re-renders included.
describe('WP04A-1..WP04A-4: Notes forms declare CodeMirror', () => {
  let tmpDir;
  let db;
  let app;
  let agent;
  let csrfToken;
  let book;
  let chapter;
  let project;

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-notes-rollout-'));
    const projectsRoot = path.join(tmpDir, 'projects');
    const appDataRoot = path.join(tmpDir, 'app');
    fs.mkdirSync(projectsRoot);
    fs.mkdirSync(appDataRoot);
    db = openDatabase(path.join(tmpDir, 'test.db'));
    runMigrations(db, MIGRATIONS_DIR);
    const { csrfPepper } = ensureAuthEnablement(appDataRoot);
    app = createApp({ appName: 'CreatorCrate', db, projectsRoot }, { appDataRoot, authState: { csrfPepper } });
    ({ agent, csrfToken } = await getDisabledModeCsrf(app, appDataRoot));
    project = app.locals.projectService.create({ title: 'Rollout Project', status: 'tbd' });
    book = app.locals.bookService.createBook({ title: 'Rollout Book' });
    chapter = app.locals.chapterService.createChapter({ bookId: book.id, title: 'Rollout Chapter' });
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  const noteForms = (html) => html.match(/<form id="note-form"[^>]*>/g) || [];
  const declares = (tag) => /\sdata-notes-editor-engine="codemirror"/.test(tag);

  it('Page Detail’s in-place Edit Page declares it, and so do the direct and validation renders (WP04A-4)', async () => {
    const note = app.locals.noteService.createNote({ chapterId: chapter.id, title: 'Page', content: 'a\r\nb' });

    const detail = noteForms((await agent.get(`/notes/${note.id}`).expect(200)).text);
    expect(detail).toHaveLength(1);
    expect(detail[0]).toContain('data-dialog-async="true"');
    expect(detail[0]).toContain(`action="/notes/${note.id}"`);
    expect(declares(detail[0])).toBe(true);

    const direct = noteForms((await agent.get(`/notes/${note.id}/edit`).expect(200)).text);
    expect(direct).toHaveLength(1);
    expect(direct[0]).toContain('data-dialog-async="true"');
    expect(direct[0]).toMatch(/\sdata-notes-standalone[\s>]/);
    expect(declares(direct[0])).toBe(true);
    expect(direct[0]).not.toContain('data-notes-editor-new-content');

    const invalid = await agent.post(`/notes/${note.id}`).set('Accept', 'text/html').type('form')
      .send(new URLSearchParams({ _csrf: csrfToken, title: '' }).toString())
      .expect(422);
    const invalidForms = noteForms(invalid.text);
    expect(invalidForms).toHaveLength(1);
    expect(declares(invalidForms[0])).toBe(true);
    // The body was left unsent, so the saved source is shown and kept.
    expect(app.locals.noteService.getNote(note.id).content).toBe('a\r\nb');
  });

  // WP04A-2: Book Detail's and Chapter Detail's New Page, which create in place.
  it('Book and Chapter New Page declare it, as new content, and so do the direct and validation renders (WP04A-4)', async () => {
    for (const [route, parent] of [
      [`/notes/books/${book.id}`, `name="bookId" value="${book.id}"`],
      [`/notes/chapters/${chapter.id}`, `name="chapterId" value="${chapter.id}"`],
    ]) {
      const html = (await agent.get(route).expect(200)).text;
      const forms = noteForms(html);
      expect(forms, route).toHaveLength(1);
      expect(forms[0]).toContain('data-dialog-async="true"');
      expect(forms[0]).toContain('action="/notes"');
      expect(declares(forms[0]), route).toBe(true);
      expect(forms[0]).toMatch(/\sdata-notes-editor-new-content[\s>]/);
      expect(html).toContain(parent);
    }

    for (const parent of [{ bookId: String(book.id) }, { chapterId: String(chapter.id) }]) {
      const invalid = await keyedNotesPost(agent).set('Accept', 'text/html').type('form')
        .send({ _csrf: csrfToken, title: '', content: 'kept', ...parent })
        .expect(422);
      const invalidForms = noteForms(invalid.text);
      expect(invalidForms).toHaveLength(1);
      expect(invalidForms[0]).toContain('data-dialog-async="true"');
      expect(invalidForms[0]).toMatch(/\sdata-notes-standalone[\s>]/);
      expect(declares(invalidForms[0])).toBe(true);
      expect(invalidForms[0]).toMatch(/\sdata-notes-editor-new-content[\s>]/);
    }
    expect(app.locals.noteService.listNotes()).toHaveLength(0);
  });

  it('Edit Page forms never carry the new-content declaration', async () => {
    const note = app.locals.noteService.createNote({ chapterId: chapter.id, title: 'Page', content: 'x' });
    const detail = noteForms((await agent.get(`/notes/${note.id}`).expect(200)).text);
    expect(detail).toHaveLength(1);
    expect(declares(detail[0])).toBe(true);
    expect(detail[0]).not.toContain('data-notes-editor-new-content');
  });

  // WP04A-3: Project Detail's Create Note, which creates in place, declares
  // the CodeMirror editor as new content, as Book/Chapter New Page do. It is
  // the one form of its route family, so its Create Note fragment carries the
  // keyed creation operation for the route's Project.
  it('Project Create Note declares it, as new content, with its keyed Project operation', async () => {
    const html = (await agent.get(`/notes/projects/${project.id}/new`).expect(200)).text;
    const forms = noteForms(html);
    expect(forms).toHaveLength(1);
    expect(forms[0]).toContain('data-dialog-async="true"');
    expect(forms[0]).toContain(`action="/notes/projects/${project.id}"`);
    expect(declares(forms[0])).toBe(true);
    expect(forms[0]).toMatch(/\sdata-notes-editor-new-content[\s>]/);
    expect(forms[0]).toContain('data-creation-operation="notes.project-note.create"');
    expect(forms[0]).toContain(`data-creation-scope="project:${project.id}"`);
    expect(html).toContain('data-note-location');
  });

  it('/notes/new declares it as new content, keyed for its own parent (WP04A-4)', async () => {
    const routes = [
      [`/notes/new?bookId=${book.id}`, `book:${book.id}`],
      [`/notes/new?chapterId=${chapter.id}`, `chapter:${chapter.id}`],
    ];
    for (const [route, scope] of routes) {
      const html = (await agent.get(route).expect(200)).text;
      const forms = noteForms(html);
      expect(forms, route).toHaveLength(1);
      expect(declares(forms[0]), route).toBe(true);
      expect(forms[0]).toMatch(/\sdata-notes-editor-new-content[\s>]/);
      expect(forms[0]).toContain('data-creation-operation="notes.page.create"');
      expect(forms[0]).toContain(`data-creation-scope="${scope}"`);
      // WP04A-F1: an ordinary visit issues nothing; a native Create prepares first.
      expect(html).not.toContain('name="_creationOperation"');
      expect(html.match(/formaction="\/notes\/new\/prepare" data-native-creation-prepare/g)).toHaveLength(1);
    }
  });

  it('an async create stores the sent body exactly, an explicitly empty one included', async () => {
    const source = '\n\n# Título 🌸\n\ttab\ntrailing  \n```js\n    indented();\n```\n<div>raw</div>\n\n';
    for (const [content, parent] of [[source, { bookId: String(book.id) }], ['', { chapterId: String(chapter.id) }]]) {
      const response = await keyedNotesPost(agent).set('Accept', 'application/json').type('form')
        .send({ _csrf: csrfToken, title: 'Exact', content, ...parent })
        .expect(201);
      expect(app.locals.noteService.getNote(response.body.page.id).content).toBe(content);
    }
  });
});
