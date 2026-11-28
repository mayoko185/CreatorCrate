import { describe, expect, beforeAll, afterAll, it } from 'vitest';
import os from 'node:os';
import { build, parseAst } from 'vite';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { createAssetManifest } from '../src/asset-manifest.js';

const PROJECT_ROOT = fileURLToPath(new URL('../', import.meta.url));
let testRoot;
let DIST_ROOT;
let MANIFEST_PATH;
const ENTRY_KEY = 'client/main.js';

function list(value) {
  if (value === undefined) return [];
  return Array.isArray(value) ? value : [value];
}

function assetPath(asset) {
  expect(typeof asset).toBe('string');
  expect(path.isAbsolute(asset)).toBe(false);
  expect(asset.startsWith('../')).toBe(false);
  return path.join(DIST_ROOT, ...asset.split('/'));
}

function expectNonEmptyAsset(asset) {
  const filePath = assetPath(asset);
  expect(fs.existsSync(filePath)).toBe(true);
  expect(fs.statSync(filePath).size).toBeGreaterThan(0);
}

function manifestDependencyKeys(record) {
  return [...list(record.imports), ...list(record.dynamicImports)];
}

// Real module requests of an ES module, read from its syntax tree (Vite's own
// parseAst), never from its text: static imports, re-exports that name a
// source, import() expressions and require() calls. A non-literal import()
// argument is reported with a null specifier.
function moduleRequests(code) {
  const requests = [];
  const staticSpecifier = (node) => {
    if (node?.type === 'Literal' && typeof node.value === 'string') return node.value;
    if (node?.type === 'TemplateLiteral' && node.expressions.length === 0) return node.quasis[0].value.cooked;
    return null;
  };
  const visit = (node) => {
    if (!node || typeof node.type !== 'string') return;
    if (node.type === 'ImportDeclaration') requests.push({ kind: 'import', specifier: node.source.value });
    else if (node.type === 'ExportAllDeclaration') requests.push({ kind: 'export-all', specifier: node.source.value });
    else if (node.type === 'ExportNamedDeclaration' && node.source) requests.push({ kind: 'export-named', specifier: node.source.value });
    else if (node.type === 'ImportExpression') requests.push({ kind: 'dynamic-import', specifier: staticSpecifier(node.source) });
    else if (node.type === 'CallExpression' && node.callee.type === 'Identifier' && node.callee.name === 'require') {
      requests.push({ kind: 'require', specifier: staticSpecifier(node.arguments[0]) });
    }
    for (const value of Object.values(node)) {
      if (Array.isArray(value)) value.forEach(visit);
      else if (value && typeof value === 'object') visit(value);
    }
  };
  visit(parseAst(code));
  return requests;
}

function resolveEmitted(fromFile, specifier) {
  return path.posix.normalize(path.posix.join(path.posix.dirname(fromFile), specifier));
}

// Requests an emitted browser module could not load: any require() call
// (browsers provide no CommonJS runtime, so even a require() of an emitted
// file fails), bare package names, non-static import() arguments and
// relative paths to files the build did not emit.
function unresolvedModuleRequests(requests, fromFile, emittedFiles) {
  return requests.flatMap(({ kind, specifier }) => {
    if (kind === 'require') return [`require ${specifier ?? '(computed)'}: CommonJS require() in a browser ES module`];
    if (specifier === null) return [`${kind} (computed): not a static specifier`];
    if (!/^\.\.?\//.test(specifier)) return [`${kind} ${specifier}: bare specifier`];
    const resolved = resolveEmitted(fromFile, specifier);
    return emittedFiles.has(resolved) ? [] : [`${kind} ${specifier}: not an emitted file (${resolved})`];
  });
}

// The retired textual scan, kept only to show the text it used to misread.
function textualBareFromMatches(code) {
  return [...code.matchAll(/\bfrom\s*["'](?![./#])[^"']+["']/g)].map((match) => match[0]);
}

describe('Vite 8 CreatorCrate browser build', () => {
  let manifest;

  let compiled;

  beforeAll(() => {
    testRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-vite-test-'));
    DIST_ROOT = path.join(testRoot, 'client');
    MANIFEST_PATH = path.join(DIST_ROOT, '.vite', 'manifest.json');
  });

  afterAll(() => {
    if (testRoot) fs.rmSync(testRoot, { recursive: true, force: true });
  });

  async function compile() {
    // Check before Vite can empty an output directory, including on a failed build.
    expect(path.relative(testRoot, DIST_ROOT), 'build output is test-owned').toBe('client');
    expect(path.relative(PROJECT_ROOT, DIST_ROOT).startsWith('..') || path.isAbsolute(path.relative(PROJECT_ROOT, DIST_ROOT)),
      'build output is outside the repository').toBe(true);
    if (!compiled) {
      compiled = await build({
        root: PROJECT_ROOT,
        configFile: path.join(PROJECT_ROOT, 'vite.config.js'),
        build: { outDir: DIST_ROOT },
        logLevel: 'silent',
      });
      manifest = JSON.parse(fs.readFileSync(MANIFEST_PATH, 'utf8'));
    }
  }

  it('bundles the real CreatorCrate browser module and stylesheet through one hashed entry', async () => {
    await compile();
    expect(fs.existsSync(MANIFEST_PATH)).toBe(true);

    const entry = manifest[ENTRY_KEY];
    expect(entry).toBeDefined();
    expect(entry.src).toBe(ENTRY_KEY);
    expect(entry.isEntry).toBe(true);
    expect(entry.file).toMatch(/^assets\/main-[A-Za-z0-9_-]+\.js$/);

    const cssFiles = list(entry.css);
    expect(cssFiles).toHaveLength(1);
    expect(cssFiles[0]).toMatch(/^assets\/main-[A-Za-z0-9_-]+\.css$/);

    expectNonEmptyAsset(entry.file);
    expectNonEmptyAsset(cssFiles[0]);

    const javascript = fs.readFileSync(assetPath(entry.file), 'utf8');
    const stylesheet = fs.readFileSync(assetPath(cssFiles[0]), 'utf8');
    expect(javascript).toContain('data-preview-enhancement');
    for (const hook of [
      'data-unified-viewer', 'data-project-assets-preview-id', 'data-asset-library-preview-id',
      'data-asset-details-viewer-trigger', 'data-release-assets-viewer-trigger',
      'data-release-detail-viewer-trigger', 'data-project-detail-viewer-trigger',
      'data-unified-viewer-play', 'data-unified-viewer-speed', 'data-unified-viewer-direction',
      'data-unified-viewer-layout', 'requestFullscreen', 'pointercancel', 'touchmove',
      'lostpointercapture', 'prefers-reduced-motion',
    ]) expect(javascript, hook).toContain(hook);
    expect(javascript).not.toMatch(/data-slideshow-scaffold|__creatorCrateSlideshowState|slideshowBound|temporarySequenceActive/);
    expect(javascript).toMatch(/import\(/);
    expect(javascript).not.toContain('globalThis.toastui');
    expect(javascript).not.toContain('creatorcrateViteFoundation');
    expect(stylesheet).toMatch(/--bg\s*:/);
    expect(stylesheet).toContain('.asset-browser-layout');
    for (const selector of ['.unified-viewer-dialog', '.unified-viewer-stage', '.unified-viewer-controls', '.slideshow-trigger']) {
      expect(stylesheet, selector).toContain(selector);
    }
    expect(stylesheet).toMatch(/touch-action:\s*none/);
    expect(stylesheet).toContain('safe-area-inset-bottom');
    expect(stylesheet).not.toMatch(/\.slideshow-(?!trigger\b)[\w-]+|\[data-slideshow-/);
    expect(stylesheet).not.toContain('--creatorcrate-vite-foundation');

    const javascriptEntries = Object.values(manifest).filter(
      (record) => record.isEntry === true && record.file?.endsWith('.js')
    );
    expect(javascriptEntries).toHaveLength(1);

    // WP04B: the one lazily loaded Notes editor is CodeMirror's module; the
    // retired Toast UI chunk and its two stylesheets are no longer built.
    const dynamicEditorKeys = list(entry.dynamicImports);
    expect(dynamicEditorKeys).toEqual(['src/static/client/notes-editor-codemirror.js']);
    const dynamicEditor = manifest[dynamicEditorKeys[0]];
    expect(dynamicEditor).toBeDefined();
    expect(dynamicEditor.isDynamicEntry).toBe(true);
    expect(dynamicEditor.src).toBe('src/static/client/notes-editor-codemirror.js');
    expectNonEmptyAsset(dynamicEditor.file);
    expect(javascript).toContain('`/vite/`');
    expect(javascript).toContain(`./${path.basename(dynamicEditor.file)}`);
    // CodeMirror's surface is styled by its module (adopted into the host's
    // shadow root); its toolbar and frame are in the main stylesheet.
    for (const selector of ['.notes-editor--codemirror', '.notes-cm-toolbar']) {
      expect(stylesheet, selector).toContain(selector);
    }

    const legacyEditorRecords = Object.entries(manifest).filter(([key, record]) => (
      /toast-ui|toastui|prosemirror/i.test(`${key} ${record.src || ''} ${record.file || ''} ${record.name || ''}`)
    ));
    expect(legacyEditorRecords).toEqual([]);
    const builtStylesheets = new Set(Object.values(manifest).flatMap((record) => [
      ...list(record.css), ...(record.file?.endsWith('.css') ? [record.file] : []),
    ]));
    expect([...builtStylesheets]).toEqual(cssFiles);
    expect(javascript).not.toMatch(/toastui|@toast-ui/i);
    expect(stylesheet).not.toMatch(/toastui-editor|ProseMirror/);
  });

  it('keeps manifest references valid and bundles entry dependencies', async () => {
    await compile();
    const javascriptFiles = new Set();

    for (const record of Object.values(manifest)) {
      if (record.file) {
        expectNonEmptyAsset(record.file);
        if (record.file.endsWith('.js')) javascriptFiles.add(record.file);
      }
      for (const asset of [...list(record.css), ...list(record.assets)]) {
        expectNonEmptyAsset(asset);
      }
      for (const dependencyKey of manifestDependencyKeys(record)) {
        expect(manifest[dependencyKey]).toBeDefined();
      }
    }

    const chunks = (Array.isArray(compiled) ? compiled : [compiled]).flatMap((result) => result.output)
      .filter((output) => output.type === 'chunk');
    const modules = chunks.flatMap((chunk) => Object.entries(chunk.modules))
      .filter(([, details]) => details.renderedLength > 0).map(([id]) => id.replaceAll('\\', '/'));
    for (const name of ['unified-viewer', 'viewer-content', 'viewer-viewport', 'viewer-fullscreen',
      'viewer-playback', 'viewer-sequence', 'comic-source', 'comic-reader-preferences', 'viewer-spread-layout',
      'project-assets-viewer', 'asset-library-viewer', 'asset-details-viewer', 'release-assets-viewer',
      'release-detail-viewer', 'project-detail-viewer']) {
      expect(modules.some((id) => id.endsWith(`/client/${name}.js`)), `${name} contributes compiled code`).toBe(true);
    }
    expect(modules.some((id) => id.endsWith('/client/slideshow.js'))).toBe(false);

    expect(modules.filter((id) => /toast-ui|toastui|prosemirror/i.test(id))).toEqual([]);

    // Module-aware graph check: parse every emitted chunk as an ES module and
    // read only its real module requests (static imports, re-exports with a
    // source, import() expressions, require() calls). Strings and template
    // text, such as CodeMirror's JavaScript completion snippets, are not module
    // requests. No request may be a require() call; every other one must be a
    // relative path to an emitted, non-empty file, and must agree with the
    // graph the bundler itself reports.
    const emittedFiles = new Set((Array.isArray(compiled) ? compiled : [compiled])
      .flatMap((result) => result.output).map((output) => output.fileName));
    expect(new Set(chunks.map((chunk) => chunk.fileName))).toEqual(javascriptFiles);
    let snippetOnlyChunks = 0;
    for (const chunk of chunks) {
      const source = fs.readFileSync(assetPath(chunk.fileName), 'utf8');
      expect(source).toBe(chunk.code);
      const requests = moduleRequests(source);
      const unresolved = unresolvedModuleRequests(requests, chunk.fileName, emittedFiles);
      expect(unresolved, `${chunk.fileName} module requests`).toEqual([]);
      for (const request of requests) expectNonEmptyAsset(resolveEmitted(chunk.fileName, request.specifier));
      const resolvedOf = (kinds) => [...new Set(requests.filter((request) => kinds.includes(request.kind))
        .map((request) => resolveEmitted(chunk.fileName, request.specifier)))].sort();
      expect(resolvedOf(['import', 'export-all', 'export-named']), `${chunk.fileName} static imports`)
        .toEqual([...chunk.imports].sort());
      expect(resolvedOf(['dynamic-import']), `${chunk.fileName} dynamic imports`)
        .toEqual([...chunk.dynamicImports].sort());
      if (textualBareFromMatches(source).length > 0) snippetOnlyChunks += 1;
    }

    // The production entry, its lazily loaded CodeMirror module and that
    // module's own lazy language chunks are all reached through the graph.
    const entryChunk = chunks.find((chunk) => chunk.isEntry);
    expect(entryChunk.fileName).toBe(manifest[ENTRY_KEY].file);
    const codeMirrorFile = manifest['src/static/client/notes-editor-codemirror.js'].file;
    expect(entryChunk.dynamicImports).toEqual([codeMirrorFile]);
    const codeMirrorChunk = chunks.find((chunk) => chunk.fileName === codeMirrorFile);
    expect(codeMirrorChunk.isDynamicEntry).toBe(true);
    expect(moduleRequests(codeMirrorChunk.code).filter((request) => request.kind === 'dynamic-import').length)
      .toBe(codeMirrorChunk.dynamicImports.length);
    // CodeMirror's snippet text is what a bare textual "from '…'" scan misread
    // as unresolved imports; it is present, and accepted, here.
    expect(textualBareFromMatches(codeMirrorChunk.code).length).toBeGreaterThan(0);
    expect(snippetOnlyChunks).toBeGreaterThan(0);
  });

  it('tells module requests apart from string and template text', () => {
    const snippets = [
      'const a = "import x from \\"left-pad\\"";',
      "const b = `import {${name}} from \"${module}\"`;",
      'const c = { label: "export * from \'pkg\'", from: "lodash" };',
      "const d = 'require(\"fs\")';",
      '// import y from "commented-out"',
    ].join('\n');
    expect(moduleRequests(snippets)).toEqual([]);

    const genuine = [
      "import left from 'left-pad';",
      "import './side-effect.js';",
      "export * from 'pkg-all';",
      "export { named } from './named.js';",
      'const later = () => import(`./lazy.js`);',
      "const bare = () => import('bare-lazy');",
      "const computed = (where) => import(`./${where}.js`);",
      "const legacy = require('cjs-only');",
      'export const local = 1;',
      snippets,
    ].join('\n');
    expect(moduleRequests(genuine)).toEqual([
      { kind: 'import', specifier: 'left-pad' },
      { kind: 'import', specifier: './side-effect.js' },
      { kind: 'export-all', specifier: 'pkg-all' },
      { kind: 'export-named', specifier: './named.js' },
      { kind: 'dynamic-import', specifier: './lazy.js' },
      { kind: 'dynamic-import', specifier: 'bare-lazy' },
      { kind: 'dynamic-import', specifier: null },
      { kind: 'require', specifier: 'cjs-only' },
    ]);
    const emitted = new Set(['assets/side-effect.js', 'assets/named.js', 'assets/lazy.js']);
    expect(unresolvedModuleRequests(moduleRequests(genuine), 'assets/main.js', emitted)).toEqual([
      'import left-pad: bare specifier',
      'export-all pkg-all: bare specifier',
      'dynamic-import bare-lazy: bare specifier',
      'dynamic-import (computed): not a static specifier',
      'require cjs-only: CommonJS require() in a browser ES module',
    ]);
    expect(unresolvedModuleRequests(moduleRequests("import './missing.js';"), 'assets/main.js', emitted))
      .toEqual(['import ./missing.js: not an emitted file (assets/missing.js)']);

    // WP04B-F2: a raw require() is rejected even when its relative destination
    // is an emitted file that the same request as an import resolves cleanly.
    const existing = "import './lazy.js';\nrequire('./lazy.js');\nrequire(`./lazy.js`);";
    expect(emitted.has(resolveEmitted('assets/main.js', './lazy.js'))).toBe(true);
    expect(unresolvedModuleRequests(moduleRequests("import './lazy.js';"), 'assets/main.js', emitted)).toEqual([]);
    expect(unresolvedModuleRequests(moduleRequests(existing), 'assets/main.js', emitted)).toEqual([
      'require ./lazy.js: CommonJS require() in a browser ES module',
      'require ./lazy.js: CommonJS require() in a browser ES module',
    ]);
    expect(unresolvedModuleRequests(moduleRequests('require(where);'), 'assets/main.js', emitted))
      .toEqual(['require (computed): CommonJS require() in a browser ES module']);
    // Positive control: require() inside snippet strings, templates and
    // comments, or as a property name, is ordinary text and stays accepted.
    const requireText = [
      'const s = { label: "require(\'./lazy.js\')", insert: \'const fs = require("fs");\' };',
      'const t = `const m = require("${name}")`;',
      '// require("./lazy.js")',
      'const o = { require: 1 }; o.require;',
    ].join('\n');
    expect(moduleRequests(requireText)).toEqual([]);
    expect(unresolvedModuleRequests(moduleRequests(requireText), 'assets/main.js', emitted)).toEqual([]);
    expect(unresolvedModuleRequests(moduleRequests(snippets), 'assets/main.js', emitted)).toEqual([]);
    expect(textualBareFromMatches(snippets).length).toBeGreaterThan(0);
  });

  it('resolves the actual Vite manifest through the backend asset helper', async () => {
    await compile();
    const assets = createAssetManifest({
      manifestPath: MANIFEST_PATH,
      distRoot: DIST_ROOT,
      requiredEntries: [ENTRY_KEY],
    });
    const entry = assets.entry(ENTRY_KEY);

    expect(entry.js).toBe(`/vite/${manifest[ENTRY_KEY].file}`);
    expect(entry.css).toEqual(manifest[ENTRY_KEY].css.map((file) => `/vite/${file}`));
    expect(entry.preload).toEqual([]);
    expect(entry.assets).toEqual([]);

    // The helper read the real relative CodeMirror module key from the same
    // manifest: it is known (not UNKNOWN_ENTRY) and correctly not an entry.
    const codeMirrorKey = 'src/static/client/notes-editor-codemirror.js';
    expect(manifest[codeMirrorKey].isDynamicEntry).toBe(true);
    expect(() => assets.entry(codeMirrorKey)).toThrow(expect.objectContaining({ code: 'NOT_ENTRY' }));
  });
});
