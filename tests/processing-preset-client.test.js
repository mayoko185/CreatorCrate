/**
 * Client-side preset management UI for the Convert / Workflow Prompt /
 * Watermark processing dialogs (/projects/:id/assets).
 *
 * This exercises the real enhanceProcessingDialogs() wiring against a small,
 * purpose-built DOM shim (no jsdom dependency in this project) that mirrors
 * the actual markup produced by presetSection()/planFooter() in
 * processing-dialogs.njk. It proves: Save as preset, Update, Rename,
 * Delete, Modified-from-preset tracking, selector refresh, Preview
 * invalidation, and that preset payloads never carry runtime-only scope
 * state (projectId/assetIds/categoryId/directory/recursive/scope).
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { reportSummary } from './helpers/processing-client-double.js';
import { decorateWatermarkDropdownOptions, enhanceProcessingDialogs, syncWatermarkFormatSettings } from '../src/static/processing.js';
import { enhanceAppDialogs, enhanceNumberInputs } from '../src/static/creatorcrate.js';

// ─── Minimal DOM shim ─────────────────────────────────────────────────────

function splitSelectorGroups(selector) {
  return selector.split(',').map((part) => part.trim()).filter(Boolean);
}

function splitCompoundParts(group) {
  return group.split(/\s+/).filter(Boolean);
}

function matchesSimple(node, part) {
  if (!node || node.nodeType !== 1) return false;
  if (part.startsWith('#')) return node.id === part.slice(1);
  let rest = part;
  if (rest.includes(':checked')) {
    if (!node.checked) return false;
    rest = rest.replace(':checked', '');
  }
  const tagMatch = rest.match(/^[a-zA-Z][\w-]*/);
  if (tagMatch) {
    if (node.tagName !== tagMatch[0].toUpperCase()) return false;
    rest = rest.slice(tagMatch[0].length);
  }
  for (const [, cls] of rest.matchAll(/\.([\w-]+)/g)) {
    if (!node.classList.contains(cls)) return false;
  }
  for (const [, name, expected] of rest.matchAll(/\[([^\]=]+)(?:="([^"]*)")?\]/g)) {
    const actual = node.getAttribute(name);
    if (actual === null) return false;
    if (expected !== undefined && actual !== expected) return false;
  }
  return true;
}

function matchesChain(node, parts) {
  const selfPart = parts[parts.length - 1];
  if (!matchesSimple(node, selfPart)) return false;
  if (parts.length === 1) return true;
  let ancestorIndex = parts.length - 2;
  let current = node.parentNode;
  while (current && ancestorIndex >= 0) {
    if (matchesSimple(current, parts[ancestorIndex])) ancestorIndex -= 1;
    current = current.parentNode;
  }
  return ancestorIndex < 0;
}

function makeNode(tagName, attrs = {}) {
  const node = {
    tagName: tagName.toUpperCase(),
    nodeType: 1,
    children: [],
    parentNode: null,
    parentElement: null,
    ownerDocument: null,
    __attrs: new Map(),
    __listeners: [],
    dataset: {},
    hidden: false,
    disabled: false,
    __checked: false,
    textContent: '',
    classList: {
      values: new Set(),
      add(...names) { names.forEach((n) => this.values.add(n)); },
      remove(...names) { names.forEach((n) => this.values.delete(n)); },
      toggle(name, force) {
        const next = force === undefined ? !this.values.has(name) : force;
        if (next) this.values.add(name); else this.values.delete(name);
        return next;
      },
      contains(name) { return this.values.has(name); },
    },
    setAttribute(name, rawValue) {
      const value = String(rawValue);
      this.__attrs.set(name, value);
      if (name === 'checked') this.checked = true;
      if (name === 'hidden') this.hidden = true;
      if (name === 'disabled') this.disabled = true;
      if (name === 'class') value.split(/\s+/).filter(Boolean).forEach((c) => this.classList.add(c));
      if (name.startsWith('data-')) {
        this.dataset[name.slice(5).replace(/-([a-z])/g, (_, c) => c.toUpperCase())] = value;
      }
    },
    getAttribute(name) { return this.__attrs.has(name) ? this.__attrs.get(name) : null; },
    hasAttribute(name) { return this.__attrs.has(name); },
    removeAttribute(name) {
      this.__attrs.delete(name);
      if (name === 'hidden') this.hidden = false;
      if (name === 'disabled') this.disabled = false;
      if (name.startsWith('data-')) {
        delete this.dataset[name.slice(5).replace(/-([a-z])/g, (_, c) => c.toUpperCase())];
      }
    },
    matches(selector) {
      return splitSelectorGroups(selector).some((group) => matchesChain(this, splitCompoundParts(group)));
    },
    closest(selector) {
      const parts = splitSelectorGroups(selector);
      let current = this;
      while (current) {
        if (parts.some((part) => matchesSimple(current, part))) return current;
        current = current.parentNode;
      }
      return null;
    },
    contains(candidate) {
      let current = candidate;
      while (current) {
        if (current === this) return true;
        current = current.parentNode;
      }
      return false;
    },
    appendChild(child) {
      if (child.parentNode) child.remove();
      this.children.push(child);
      child.parentNode = this;
      child.parentElement = this;
      const doc = this.ownerDocument || (this.nodeType === 9 ? this : null);
      const adopt = (n) => { n.ownerDocument = doc; n.children.forEach(adopt); };
      adopt(child);
      if (this.tagName === 'SELECT' && child.tagName === 'OPTION') this.options.push(child);
      return child;
    },
    insertBefore(child, referenceNode) {
      if (child.parentNode) child.remove();
      const index = this.children.indexOf(referenceNode);
      if (index < 0) return this.appendChild(child);
      this.children.splice(index, 0, child);
      child.parentNode = this;
      child.parentElement = this;
      const doc = this.ownerDocument || (this.nodeType === 9 ? this : null);
      const adopt = (n) => { n.ownerDocument = doc; n.children.forEach(adopt); };
      adopt(child);
      return child;
    },
    append(...nodes) { nodes.forEach((n) => { if (n && typeof n === 'object') this.appendChild(n); }); },
    replaceChildren(...nodes) {
      this.children.slice().forEach((child) => child.remove());
      this.append(...nodes);
    },
    after(...nodes) {
      const parent = this.parentNode;
      if (!parent) return;
      let reference = this.nextSibling;
      nodes.forEach((n) => {
        if (reference) parent.insertBefore(n, reference);
        else parent.appendChild(n);
      });
    },
    remove() {
      const parent = this.parentNode;
      if (!parent) return;
      const index = parent.children.indexOf(this);
      if (index >= 0) parent.children.splice(index, 1);
      if (parent.tagName === 'SELECT') {
        const optionIndex = parent.options.indexOf(this);
        if (optionIndex >= 0) parent.options.splice(optionIndex, 1);
      }
      this.parentNode = null;
      this.parentElement = null;
    },
    cloneNode(deep) {
      const clone = makeNode(this.tagName.toLowerCase());
      this.__attrs.forEach((value, name) => clone.setAttribute(name, value));
      clone.checked = this.checked;
      clone.value = this.value;
      clone.textContent = this.textContent;
      if (deep) this.children.forEach((child) => clone.appendChild(child.cloneNode(true)));
      return clone;
    },
    addEventListener(type, handler) { this.__listeners.push({ type, handler }); },
    removeEventListener(type, handler) {
      const index = this.__listeners.findIndex((l) => l.type === type && l.handler === handler);
      if (index >= 0) this.__listeners.splice(index, 1);
    },
    dispatch(type, props = {}) {
      const event = {
        type,
        target: props.target || this,
        defaultPrevented: false,
        preventDefault() { this.defaultPrevented = true; },
        ...props,
      };
      let node = event.target;
      while (node) {
        node.__listeners.filter((l) => l.type === type).forEach((l) => l.handler(event));
        node = node.parentNode;
      }
      return event;
    },
    dispatchEvent(event) { return this.dispatch(event.type, { ...event, target: this }); },
    focus() { this.focused = true; },
    querySelectorAll(selector) {
      const groups = splitSelectorGroups(selector).map(splitCompoundParts);
      const result = [];
      const visit = (node) => {
        node.children.forEach((child) => {
          if (groups.some((parts) => matchesChain(child, parts))) result.push(child);
          visit(child);
        });
      };
      visit(this);
      return result;
    },
    querySelector(selector) { return this.querySelectorAll(selector)[0] || null; },
  };
  if (node.tagName === 'SELECT') node.options = [];
  if (node.tagName === 'TEMPLATE') node.content = makeNode('template-content');
  // id/name/type/value are reflected attributes in real DOM: plain property
  // assignment (as processing.js does for rule-row radio names) must stay
  // visible to attribute-based selector matching, so back them by __attrs.
  ['id', 'name', 'type', 'value'].forEach((attrName) => {
    Object.defineProperty(node, attrName, {
      get() { return node.__attrs.has(attrName) ? node.__attrs.get(attrName) : ''; },
      set(value) { node.__attrs.set(attrName, String(value)); },
    });
  });
  Object.defineProperty(node, 'nextSibling', {
    get() {
      const siblings = node.parentNode?.children;
      return siblings ? siblings[siblings.indexOf(node) + 1] || null : null;
    },
  });
  Object.defineProperty(node, 'innerHTML', {
    get() { return ''; },
    set() { node.children.slice().forEach((child) => child.remove()); },
  });
  // Real radio inputs sharing a `name` are mutually exclusive within their
  // tree; the shim has no native form association, so emulate it here.
  Object.defineProperty(node, 'checked', {
    get() { return node.__checked; },
    set(value) {
      node.__checked = value;
      if (value && node.type === 'radio' && node.name) {
        let top = node;
        while (top.parentNode) top = top.parentNode;
        top.querySelectorAll(`input[type="radio"][name="${node.name}"]`).forEach((radio) => {
          if (radio !== node) radio.__checked = false;
        });
      }
    },
  });
  Object.entries(attrs).forEach(([name, value]) => node.setAttribute(name, value));
  return node;
}

function makeDocument() {
  const doc = makeNode('document');
  doc.nodeType = 9;
  doc.ownerDocument = doc;
  doc.getElementById = (id) => doc.querySelector(`#${id}`);
  doc.createElement = (tag) => makeNode(tag);
  doc.defaultView = {
    Event: function FakeEvent(type, opts) { this.type = type; Object.assign(this, opts); },
    confirm: vi.fn(() => true),
    location: { search: '' },
    URLSearchParams,
    // The shared creation controller sends through the page window's fetch
    // (the stubbed global, resolved at call time).
    fetch: (...args) => globalThis.fetch(...args),
  };
  return doc;
}

async function flush() {
  for (let i = 0; i < 20; i += 1) await Promise.resolve();
}

// ─── Fixture builders (mirror processing-dialogs.njk output) ────────────

function addOption(select, value, label = value) {
  const option = makeNode('option', { value });
  option.textContent = label;
  select.appendChild(option);
  return option;
}

function buildField(doc, { field, type, tag = 'input', inputType = 'text', omitIfEmpty = false, checked, value, options } = {}) {
  const attrs = { 'data-processing-field': field, 'data-processing-type': type };
  if (omitIfEmpty) attrs['data-processing-omit-if-empty'] = 'true';
  if (tag === 'select') {
    const select = makeNode('select', attrs);
    (options || []).forEach(([v, label]) => addOption(select, v, label));
    if (value !== undefined) select.value = value;
    return select;
  }
  if (inputType === 'checkbox') {
    const input = makeNode('input', { ...attrs, type: 'checkbox' });
    input.checked = Boolean(checked);
    return input;
  }
  const input = makeNode('input', { ...attrs, type: inputType });
  if (value !== undefined) input.value = value;
  return input;
}

// Save as preset and Import presets require a creation key, so the fixture
// carries the controller attributes processing-dialogs.njk renders.
const PRESET_SCOPES = Object.freeze({
  convert: 'processing-presets:convert',
  workflow: 'processing-presets:workflow-prompt',
  watermark: 'processing-presets:watermark',
});

function buildPresetSection(prefix) {
  const scope = PRESET_SCOPES[prefix];
  const wrap = makeNode('div', { class: 'field app-dialog-field' });
  const select = makeNode('select', { 'data-processing-preset-select': '' });
  addOption(select, '', 'Custom');
  wrap.appendChild(select);
  const modified = makeNode('p', { 'data-processing-preset-modified': '', hidden: '' });
  wrap.appendChild(modified);

  const actions = makeNode('div', { 'data-processing-preset-actions': '' });
  const saveBtn = makeNode('button', { type: 'button', 'data-processing-preset-save': '' });
  const updateBtn = makeNode('button', { type: 'button', 'data-processing-preset-update': '', disabled: '' });
  const renameBtn = makeNode('button', { type: 'button', 'data-processing-preset-rename': '', disabled: '' });
  const deleteBtn = makeNode('button', { type: 'button', 'data-processing-preset-delete': '', disabled: '' });
  const exportBtn = makeNode('button', { type: 'button', 'data-processing-preset-export': '', disabled: '' });
  const importBtn = makeNode('button', {
    type: 'button',
    'data-processing-preset-import': '',
    'data-creation-operation': 'processing.preset.import',
    'data-creation-scope': scope,
  });
  const importInput = makeNode('input', { type: 'file', 'data-processing-preset-import-input': '', hidden: '' });
  importInput.files = [];
  actions.append(saveBtn, updateBtn, renameBtn, deleteBtn, exportBtn, importBtn, importInput);
  wrap.appendChild(actions);

  const nameForm = makeNode('form', {
    'data-processing-preset-name-form': '',
    hidden: '',
    'data-creation-operation': 'processing.preset.create',
    'data-creation-scope': scope,
  });
  const label = makeNode('label', { 'data-processing-preset-name-label': '' });
  const nameInput = makeNode('input', { type: 'text', 'data-processing-preset-name-input': '' });
  nameForm.append(label, nameInput);
  const submit = makeNode('button', { type: 'submit', 'data-processing-preset-name-submit': '' });
  const cancel = makeNode('button', { type: 'button', 'data-processing-preset-name-cancel': '' });
  nameForm.append(submit, cancel);
  wrap.appendChild(nameForm);

  return {
    wrap, select, modified, saveBtn, updateBtn, renameBtn, deleteBtn, exportBtn, importBtn, importInput,
    nameForm, nameInput, cancel,
  };
}

function buildPlanFooter() {
  const error = makeNode('div', { 'data-processing-error': '', hidden: '' });
  const errorText = makeNode('p', { 'data-processing-error-text': '' });
  error.appendChild(errorText);
  const plan = makeNode('div', { 'data-processing-plan': '', hidden: '' });
  const result = makeNode('div', { 'data-processing-result': '', hidden: '' });
  const status = makeNode('div', { 'data-processing-status': '' });
  const previewBtn = makeNode('button', { type: 'button', 'data-processing-preview': '' });
  const applyBtn = makeNode('button', { type: 'button', 'data-processing-apply': '', disabled: '' });
  return { error, errorText, plan, result, status, previewBtn, applyBtn, nodes: [error, plan, result, status, previewBtn, applyBtn] };
}

function mountDialog(doc, dialogId, root) {
  const dialog = makeNode('dialog', { id: dialogId });
  dialog.appendChild(root);
  const trigger = makeNode('button', { type: 'button', 'data-dialog-open': dialogId });
  doc.appendChild(dialog);
  doc.appendChild(trigger);
  return { dialog, trigger };
}

function attachSharedConfirmationDialog(doc) {
  const dialog = makeNode('dialog', { id: 'app-confirmation-dialog', 'data-app-dialog': '' });
  const title = makeNode('h2', { id: 'app-confirmation-dialog-title' });
  title.textContent = 'Confirm action';
  const message = makeNode('p', { 'data-app-dialog-confirmation-message': '' });
  const close = makeNode('button', { type: 'button', 'data-dialog-close': '' });
  const cancel = makeNode('button', { type: 'button', 'data-dialog-close': '', 'data-app-dialog-confirmation-cancel': '' });
  const confirm = makeNode('button', { type: 'button', 'data-app-dialog-confirmation-confirm': '' });
  confirm.textContent = 'Confirm';
  dialog.showModal = vi.fn(() => { dialog.open = true; dialog.setAttribute('open', ''); });
  dialog.close = vi.fn(() => { dialog.open = false; dialog.removeAttribute('open'); dialog.dispatch('close'); });
  dialog.append(title, message, close, cancel, confirm);
  doc.appendChild(dialog);
  return { dialog, title, message, close, cancel, confirm };
}

function attachEnhancedPresetDropdown(fixture) {
  const dropdown = makeNode('details', { 'data-cc-dropdown': '' });
  const summary = makeNode('summary');
  dropdown.appendChild(summary);
  fixture.preset.wrap.appendChild(dropdown);
  return summary;
}

function buildConvertRoot(doc, projectId = '1') {
  const root = makeNode('div', {
    'data-processing-root': '', 'data-processing-operation': 'convert',
    'data-project-id': projectId, 'data-csrf': 'csrf-token',
  });
  const preset = buildPresetSection('convert');
  root.appendChild(preset.wrap);
  const format = buildField(doc, { field: 'format', type: 'string', tag: 'select', options: [['png', 'PNG'], ['webp', 'WebP']], value: 'webp' });
  const quality = buildField(doc, { field: 'quality', type: 'int', omitIfEmpty: true, value: '' });
  const originalHandling = buildField(doc, { field: 'originalHandling', type: 'string', tag: 'select', options: [['keep', 'Keep'], ['delete', 'Delete']], value: 'keep' });
  root.append(format, quality, originalHandling);
  const footer = buildPlanFooter();
  footer.nodes.forEach((node) => root.appendChild(node));
  const mounted = mountDialog(doc, 'processing-convert-dialog', root);
  return { root, preset, format, quality, originalHandling, footer, ...mounted };
}

function buildRuleRowTemplate() {
  const template = makeNode('template', { 'data-processing-rule-row-template': '' });
  const row = makeNode('li', { 'data-processing-rule-row': '' });
  const type = makeNode('div', { 'data-processing-rule-type': '' });
  const fieldset = makeNode('fieldset');
  const nativeSelect = makeNode('select', {
    id: 'workflow-rule-operation',
    'data-cc-dropdown-native-select': '',
    'data-processing-rule-operation': '',
  });
  const dropdown = makeNode('details', {
    id: 'workflow-rule-operation-dropdown',
    'data-cc-dropdown': '',
    'data-cc-dropdown-mode': 'single',
    'data-cc-dropdown-dispatch-native-change': '',
    hidden: '',
  });
  const summary = makeNode('summary', {
    id: 'workflow-rule-operation-dropdown-trigger',
    'aria-controls': 'workflow-rule-operation-dropdown-options',
    'aria-label': 'Operation filter: Remove',
  });
  const summaryCurrent = makeNode('span', { 'data-cc-dropdown-summary-current': '' });
  summaryCurrent.textContent = 'Remove';
  summary.appendChild(summaryCurrent);
  const panel = makeNode('div', {
    id: 'workflow-rule-operation-dropdown-options',
    class: 'asset-filter-multiselect-panel',
  });

  ['remove', 'replace', 'prepend', 'append'].forEach((value, index) => {
    addOption(nativeSelect, value, value[0].toUpperCase() + value.slice(1));
    const option = makeNode('div', { class: 'asset-filter-multiselect-option' });
    const label = makeNode('label', { for: `workflow-rule-operation-option-${index + 1}` });
    label.textContent = value[0].toUpperCase() + value.slice(1);
    const input = makeNode('input', {
      id: `workflow-rule-operation-option-${index + 1}`,
      type: 'radio',
      value,
    });
    input.checked = index === 0;
    label.appendChild(input);
    option.appendChild(label);
    panel.appendChild(option);
  });

  nativeSelect.value = 'remove';
  dropdown.append(summary, panel);
  fieldset.append(nativeSelect, dropdown);
  type.appendChild(fieldset);
  row.appendChild(type);
  row.appendChild(makeNode('input', { type: 'text', 'data-processing-rule-text': '' }));
  const search = makeNode('input', { type: 'text', 'data-processing-rule-search': '', hidden: '' });
  const replacement = makeNode('input', { type: 'text', 'data-processing-rule-replacement': '', hidden: '' });
  row.append(search, replacement);
  const actions = makeNode('span', { class: 'processing-rule-actions' });
  actions.append(
    makeNode('button', {
      type: 'button', 'data-processing-toggle-rule': '', 'aria-pressed': 'true', 'aria-label': 'Disable rule', title: 'Disable rule',
    }),
    makeNode('button', { type: 'button', 'data-processing-remove-rule': '' }),
  );
  row.appendChild(actions);
  template.content.appendChild(row);
  return template;
}

let workflowDialogCount = 0;

function buildWorkflowRoot(doc, projectId = '1') {
  const root = makeNode('div', {
    'data-processing-root': '', 'data-processing-operation': 'workflow-prompt',
    'data-project-id': projectId, 'data-csrf': 'csrf-token',
  });
  const preset = buildPresetSection('workflow');
  root.appendChild(preset.wrap);
  root.appendChild(buildRuleRowTemplate());
  const sides = {};
  ['positive', 'negative'].forEach((side) => {
    const section = makeNode('div', { 'data-processing-rules': side });
    const list = makeNode('ul', { 'data-processing-rule-list': '' });
    section.appendChild(list);
    const addButton = makeNode('button', { type: 'button', 'data-processing-add-rule': side });
    section.appendChild(addButton);
    root.appendChild(section);
    sides[side] = { section, list, addButton };
  });
  const footer = buildPlanFooter();
  footer.nodes.forEach((node) => root.appendChild(node));
  workflowDialogCount += 1;
  const mounted = mountDialog(doc, `processing-workflow-dialog-${workflowDialogCount}`, root);
  return { root, preset, sides, footer, ...mounted };
}

function buildWatermarkRoot(doc, projectId = '1', dialogId = 'processing-watermark-dialog') {
  const root = makeNode('div', {
    'data-processing-root': '', 'data-processing-operation': 'watermark',
    'data-project-id': projectId, 'data-csrf': 'csrf-token',
  });
  const preset = buildPresetSection('watermark');
  root.appendChild(preset.wrap);

  const watermarkSelect = buildField(doc, { field: 'watermarkId', type: 'int-or-null', tag: 'select', options: [] });
  watermarkSelect.id = 'watermark-resource-select';
  const setDefaultButton = makeNode('button', { type: 'button', 'data-processing-set-default-watermark': '', disabled: '' });
  const defaultStatus = makeNode('p', { 'data-processing-watermark-default-status': '', hidden: '' });
  root.append(watermarkSelect, setDefaultButton, defaultStatus);

  const mode = makeNode('input', {
    type: 'hidden', 'data-processing-field': 'mode', 'data-processing-type': 'string', value: 'custom', 'data-processing-default-value': 'custom',
  });
  root.appendChild(mode);

  const scope = makeNode('fieldset', { 'data-processing-scope': '' });
  scope.appendChild(makeNode('input', {
    type: 'radio', value: 'project', 'data-processing-scope-option': 'project', checked: '',
  }));
  root.appendChild(scope);

  // Placement / geometry
  const position = buildField(doc, { field: 'position', type: 'string', tag: 'select', options: [['bl', 'Bottom-left'], ['tr', 'Top-right']], value: 'bl' });
  const marginRatio = buildField(doc, { field: 'marginRatio', type: 'float', omitIfEmpty: true, value: '0.02' });
  // Resize
  const maxDimension = buildField(doc, { field: 'maxDimension', type: 'int', omitIfEmpty: true, value: '1100' });
  // Output
  const primaryFormat = buildField(doc, { field: 'primaryFormat', type: 'string', tag: 'select', options: [['none', 'None'], ['png', 'PNG'], ['jpeg', 'JPG'], ['webp', 'WebP']], value: 'png' });
  const secondaryFormat = buildField(doc, { field: 'secondaryFormat', type: 'string', tag: 'select', options: [['none', 'None'], ['png', 'PNG'], ['jpeg', 'JPG'], ['webp', 'WebP']], value: 'none' });
  const resizedFormat = buildField(doc, { field: 'resizedFormat', type: 'string', tag: 'select', options: [['none', 'None'], ['png', 'PNG'], ['jpeg', 'JPG'], ['webp', 'WebP']], value: 'none' });
  const outputCategorySlug = buildField(doc, { field: 'outputCategorySlug', type: 'string', tag: 'select', options: [['wm', 'Watermarked'], ['wm-lq', 'Watermarked low quality']], value: 'wm' });
  const outputCategoryHelp = makeNode('p', { 'data-processing-output-category-help': '' });
  // Format-dependent output settings
  const quality = buildField(doc, { field: 'quality', type: 'int', omitIfEmpty: true, value: '90' });
  const webpLossless = buildField(doc, { field: 'webpLossless', type: 'bool', inputType: 'checkbox', checked: false });
  const jpegBackground = buildField(doc, { field: 'jpegBackground', type: 'string', omitIfEmpty: true, value: 'white' });
  // Canonical suffix fields
  const unresizedSuffix = buildField(doc, { field: 'unresizedSuffix', type: 'string', omitIfEmpty: true, value: '_wm' });
  const resizedSuffix = buildField(doc, { field: 'resizedSuffix', type: 'string', omitIfEmpty: true, value: '_lq_wm' });
  // Delete source
  const deleteSource = buildField(doc, { field: 'deleteSource', type: 'bool', inputType: 'checkbox', checked: false });
  // Archive controls intentionally live in the standalone Archives dialog.
  root.append(
    position, marginRatio, maxDimension, primaryFormat, secondaryFormat, resizedFormat, outputCategorySlug, outputCategoryHelp, quality, webpLossless, jpegBackground,
    unresizedSuffix, resizedSuffix, deleteSource,
  );

  const previewSection = makeNode('section', { 'data-processing-watermark-preview': '', hidden: '' });
  const previewState = makeNode('p', { 'data-processing-watermark-preview-state': '' });
  const previewSource = makeNode('p', { 'data-processing-watermark-preview-source': '', hidden: '' });
  const previewImageWrap = makeNode('div', { 'data-processing-watermark-preview-image-wrap': '', hidden: '' });
  const previewImage = makeNode('img', { 'data-processing-watermark-preview-image': '' });
  previewImageWrap.appendChild(previewImage);
  previewSection.append(previewState, previewSource, previewImageWrap);
  root.appendChild(previewSection);

  const footer = buildPlanFooter();
  footer.nodes.forEach((node) => root.appendChild(node));
  const mounted = mountDialog(doc, dialogId, root);
  return {
    root, preset, watermarkSelect, setDefaultButton, defaultStatus, position, marginRatio, maxDimension,
    primaryFormat, secondaryFormat, resizedFormat, outputCategorySlug, outputCategoryHelp, quality, webpLossless, jpegBackground, unresizedSuffix, resizedSuffix,
    deleteSource, footer, scope, previewSection, previewState, previewSource, previewImageWrap, previewImage, ...mounted,
  };
}

function buildManageWatermarksRoot(doc) {
  const root = makeNode('div', {
    'data-processing-manage-watermarks': '',
    'data-csrf': 'csrf-token',
  });
  const error = makeNode('div', { 'data-processing-error': '', hidden: '' });
  const errorText = makeNode('p', { 'data-processing-error-text': '' });
  error.appendChild(errorText);
  const list = makeNode('ul', { 'data-processing-watermark-list': '' });
  const scanButton = makeNode('button', { type: 'button', 'data-processing-scan-watermarks': '' });
  const status = makeNode('div', { 'data-processing-status': '' });
  root.append(error, list, scanButton, status);
  const mounted = mountDialog(doc, 'processing-manage-watermarks-dialog', root);
  return { root, error, errorText, list, scanButton, status, ...mounted };
}

function buildManageScaleMapRoot(doc) {
  const root = makeNode('div', { 'data-processing-manage-scale-map': '', 'data-csrf': 'csrf-token' });
  const error = makeNode('div', { 'data-processing-error': '', hidden: '' });
  const errorText = makeNode('p', { 'data-processing-error-text': '' });
  error.appendChild(errorText);
  const editor = makeNode('div', { 'data-processing-scale-map-editor': '' });
  const rows = makeNode('div', { 'data-processing-scale-map-rows': '' });
  const addRow = makeNode('button', { type: 'button', 'data-processing-scale-map-add-row': '' });
  const defaultInput = makeNode('input', { 'data-processing-scale-map-default': '' });
  const save = makeNode('button', { type: 'button', 'data-processing-scale-map-save': '' });
  const status = makeNode('div', { 'data-processing-status': '' });
  editor.append(rows, addRow, defaultInput, save);
  root.append(error, editor, status);
  const mounted = mountDialog(doc, 'processing-manage-scale-map-dialog', root);
  return { root, error, errorText, rows, addRow, defaultInput, save, status, ...mounted };
}

// ─── Fetch mock: an in-memory preset store shaped like the real routes ──

function makeFetchMock() {
  const presets = new Map();
  const candidates = [{ id: 7, filename: 'oliver.png', relativePath: 'watermarks/oliver.png' }];
  let nextId = 100;
  let scaleMapDefinition = { '1024x1024': 0.37, default: 0.1 };
  let defaultWatermarkId = null;
  const calls = [];

  let nextOperation = 1;
  function ok(body) { return { ok: true, status: 200, json: async () => body }; }
  function fail(status, code, message) {
    return { ok: false, status, json: async () => ({ ok: false, error: { code, message } }) };
  }
  // The keyed creation answers of POST /processing/presets and /import.
  function committed(operationId, result, fields) {
    return {
      ok: true,
      status: 201,
      json: async () => ({
        status: 'ok',
        creation: { disposition: 'committed', replayed: false, operationId, result: { state: 'available', result } },
        ...fields,
      }),
    };
  }
  function rejected(operationId, outcomeCode, errors) {
    const message = 'The preset was not saved because a preset with this name already exists.';
    return {
      ok: false,
      status: 422,
      json: async () => ({
        status: 'error',
        code: 'CREATION_REJECTED',
        message,
        creation: { disposition: 'rejected', replayed: false, operationId, outcomeCode, message, fields: errors },
        errors,
      }),
    };
  }
  const operationOf = (init) => {
    const ticket = init.headers?.['Idempotency-Key'];
    return typeof ticket === 'string' ? ticket.replace(/^ticket-/, '') : null;
  };

  const fetchMock = vi.fn(async (url, init = {}) => {
    const method = init.method || 'POST';
    const body = init.body ? JSON.parse(init.body) : undefined;
    calls.push({ url, method, body });

    if (url.startsWith('/processing/presets') && method === 'GET') {
      const params = new URLSearchParams(url.split('?')[1] || '');
      const operationType = params.get('operationType');
      const list = Array.from(presets.values()).filter((p) => !operationType || p.operationType === operationType);
      return ok({ ok: true, presets: list });
    }
    if (url === '/creation-operations' && method === 'POST') {
      const operationId = String(nextOperation).padStart(32, '0');
      nextOperation += 1;
      return {
        ok: true,
        status: 201,
        json: async () => ({
          status: 'ok',
          creation: {
            disposition: 'issued', ticket: `ticket-${operationId}`, operationId,
            operationType: body.operationType, scope: body.scope, keyEnforcement: 'required',
          },
        }),
      };
    }
    if ((url === '/processing/presets' || url === '/processing/presets/import') && method === 'POST' && !operationOf(init)) {
      return { ok: false, status: 428, json: async () => ({ status: 'error', code: 'CREATION_KEY_REQUIRED', creation: { disposition: 'key-required' } }) };
    }
    if (url === '/processing/presets' && method === 'POST') {
      const operationId = operationOf(init);
      const existing = Array.from(presets.values())
        .find((p) => p.operationType === body.operationType && p.displayName === body.displayName);
      if (existing) {
        return rejected(operationId, 'PRESET_NAME_TAKEN', {
          displayName: 'A preset with that operation type and display name already exists.',
        });
      }
      const preset = {
        id: nextId, operationType: body.operationType, displayName: body.displayName,
        config: body.config, watermarkId: null,
      };
      nextId += 1;
      presets.set(String(preset.id), preset);
      return committed(operationId, preset, { preset });
    }
    if (url === '/processing/presets/import' && method === 'POST') {
      const operationId = operationOf(init);
      const imported = [];
      let renamed = 0;
      for (const entry of body.presets || []) {
        const baseName = entry.displayName;
        let displayName = baseName;
        let suffix = 0;
        while (Array.from(presets.values()).some((preset) => (
          preset.operationType === body.operationType
          && preset.displayName.toLowerCase() === displayName.toLowerCase()
        ))) {
          suffix += 1;
          displayName = `${baseName} (${suffix})`;
        }
        if (displayName !== baseName) renamed += 1;
        const preset = {
          id: nextId, operationType: body.operationType, displayName,
          config: entry.config, watermarkId: null,
        };
        nextId += 1;
        presets.set(String(preset.id), preset);
        imported.push(preset);
      }
      const summary = { operationType: body.operationType, imported: imported.length, renamed, presets: imported };
      return committed(operationId, summary, { imported: imported.length, renamed, presets: imported });
    }
    const renameMatch = url.match(/^\/processing\/presets\/(\d+)\/rename$/);
    if (renameMatch && method === 'POST') {
      const preset = presets.get(renameMatch[1]);
      if (!preset) return fail(404, 'PRESET_NOT_FOUND', 'Processing preset not found.');
      const dup = Array.from(presets.values())
        .find((p) => p.id !== preset.id && p.operationType === preset.operationType && p.displayName === body.displayName);
      if (dup) return fail(409, 'PRESET_NAME_CONFLICT', 'A preset with that operation type and display name already exists.');
      preset.displayName = body.displayName;
      return ok({ ok: true, preset });
    }
    const replaceMatch = url.match(/^\/processing\/presets\/(\d+)\/replace$/);
    if (replaceMatch && method === 'POST') {
      const preset = presets.get(replaceMatch[1]);
      if (!preset) return fail(404, 'PRESET_NOT_FOUND', 'Processing preset not found.');
      preset.config = body.config;
      if (Object.hasOwn(body, 'watermarkId')) preset.watermarkId = body.watermarkId;
      return ok({ ok: true, preset });
    }
    const deleteMatch = url.match(/^\/processing\/presets\/(\d+)\/delete$/);
    if (deleteMatch && method === 'POST') {
      const id = deleteMatch[1];
      if (!presets.has(id)) return fail(404, 'PRESET_NOT_FOUND', 'Processing preset not found.');
      presets.delete(id);
      return ok({ ok: true, id: Number(id) });
    }
    if (url === '/processing/watermarks/default' && method === 'GET') return ok({ ok: true, watermarkId: defaultWatermarkId });
    if (url === '/processing/watermarks/default' && method === 'POST') {
      defaultWatermarkId = body.watermarkId;
      return ok({ ok: true, watermarkId: defaultWatermarkId });
    }
    if (url === '/processing/watermarks' && method === 'GET') return ok({ ok: true, watermarks: candidates });
    if (url === '/processing/watermarks/scan' && method === 'POST') return ok({ ok: true, scan: { added: 1, updated: 0, restored: 0, removed: 0, total: candidates.length }, watermarks: candidates });
    if (url === '/processing/scale-map' && method === 'GET') return ok({ ok: true, definition: scaleMapDefinition });
    if (url === '/processing/scale-map/replace' && method === 'POST') {
      scaleMapDefinition = body.definition;
      return ok({ ok: true, definition: scaleMapDefinition });
    }
    if (url === '/projects/1/assets/processing/watermark/plan' && method === 'POST') {
      return ok({ ok: true, plan: { operation: 'watermark', counts: {}, items: [] } });
    }
    if (url === '/projects/1/assets/processing/watermark/preview-image' && method === 'POST') {
      return {
        ok: true,
        status: 200,
        headers: {
          get(name) {
            return {
              'Content-Type': 'image/png',
              'X-CreatorCrate-Preview-Source': 'source.png',
              'X-CreatorCrate-Preview-Eligible-Count': '2',
              'X-CreatorCrate-Preview-Variant': 'resized',
            }[name] || null;
          },
        },
        blob: async () => new Blob(['preview-bytes'], { type: 'image/png' }),
      };
    }
    if (url === '/projects/1/assets/processing/watermark/apply' && method === 'POST') {
      return ok({ ok: true, result: { generatedCount: 1, requestedCount: 1 } });
    }
  throw new Error(`Unhandled fetch: ${method} ${url}`);
  });

  return {
    fetchMock,
    presets,
    candidates,
    calls,
    getScaleMap: () => scaleMapDefinition,
    setDefaultWatermarkId: (id) => { defaultWatermarkId = id; },
    seed: (preset) => presets.set(String(preset.id), preset),
  };
}

// ─── Tests ────────────────────────────────────────────────────────────────

describe('Processing dialog preset management', () => {
  let doc;
  let fetchState;

  beforeEach(() => {
    doc = makeDocument();
    fetchState = makeFetchMock();
    vi.stubGlobal('document', doc);
    vi.stubGlobal('fetch', fetchState.fetchMock);
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  async function openDialog(fixture) {
    doc.dispatch('click', { target: fixture.trigger });
    await flush();
  }

  describe('Convert dialog', () => {
    it('shows Save as preset enabled and Update/Rename/Delete disabled from Custom', async () => {
      const fixture = buildConvertRoot(doc);
      enhanceProcessingDialogs(doc);
      await openDialog(fixture);

      expect(fixture.preset.saveBtn.disabled).toBeFalsy();
      expect(fixture.preset.updateBtn.disabled).toBe(true);
      expect(fixture.preset.renameBtn.disabled).toBe(true);
      expect(fixture.preset.deleteBtn.disabled).toBe(true);
      expect(fixture.preset.exportBtn.disabled).toBe(true);
    });

    it('exports every saved Convert configuration, independent of selection or unsaved form changes', async () => {
      let exportedBlob;
      vi.stubGlobal('URL', {
        createObjectURL: vi.fn((blob) => { exportedBlob = blob; return 'blob:creatorcrate-preset'; }),
        revokeObjectURL: vi.fn(),
      });
      const fixture = buildConvertRoot(doc);
      fetchState.seed({
        id: 5, operationType: 'convert', displayName: 'Patreon',
        config: { format: 'webp', quality: 85, originalHandling: 'move' },
        systemKey: 'convert-system', watermarkId: null,
      });
      fetchState.seed({
        id: 6, operationType: 'convert', displayName: 'Social',
        config: { format: 'png', quality: 72, originalHandling: 'keep' },
        watermarkId: null,
      });
      enhanceProcessingDialogs(doc);
      await openDialog(fixture);

      fixture.preset.select.value = '5';
      fixture.preset.select.dispatch('change', { target: fixture.preset.select });
      fixture.quality.value = '60';
      fixture.quality.dispatch('change', { target: fixture.quality });
      fixture.preset.exportBtn.dispatch('click');
      await flush();

      const exported = JSON.parse(await exportedBlob.text());
      expect(exported).toEqual({
        creatorcrate: 'processing-presets',
        version: 1,
        operationType: 'convert',
        presets: [
          {
            displayName: 'Patreon',
            config: { format: 'webp', quality: 85, originalHandling: 'move' },
          },
          {
            displayName: 'Social',
            config: { format: 'png', quality: 72, originalHandling: 'keep' },
          },
        ],
      });
      expect(fixture.preset.exportBtn.disabled).toBe(false);
    });

    it('imports every preset, persists through the bundle endpoint, refreshes the selector, and leaves the form alone', async () => {
      const fixture = buildConvertRoot(doc);
      enhanceProcessingDialogs(doc);
      await openDialog(fixture);
      fixture.root.__ccPreviewValid = true;
      fixture.footer.applyBtn.disabled = false;

      fixture.preset.importInput.files = [{
        text: async () => JSON.stringify({
          creatorcrate: 'processing-presets', version: 1, operationType: 'convert',
          presets: [
            { displayName: 'Imported A', config: { format: 'png', quality: 72, originalHandling: 'keep' } },
            { displayName: 'Imported B', config: { format: 'webp', quality: 80, originalHandling: 'delete' } },
          ],
        }),
      }];
      fixture.preset.importInput.dispatch('change', { target: fixture.preset.importInput });
      await flush();

      expect(fixture.format.value).toBe('webp');
      expect(fixture.quality.value).toBe('');
      expect(fixture.originalHandling.value).toBe('keep');
      expect(fixture.preset.select.value).toBe('');
      expect(fixture.preset.exportBtn.disabled).toBe(false);
      expect(fixture.preset.select.options.some((o) => o.textContent === 'Imported A')).toBe(true);
      expect(fixture.preset.select.options.some((o) => o.textContent === 'Imported B')).toBe(true);
      expect(fixture.root.__ccPreviewValid).toBe(true);
      expect(fixture.footer.applyBtn.disabled).toBe(false);
      expect(fixture.footer.error.hidden).toBe(true);
      expect(fixture.footer.status.textContent).toContain('Imported 2 presets.');
      const importCall = fetchState.calls.find((call) => call.url === '/processing/presets/import');
      expect(importCall.body.presets).toHaveLength(2);
      expect(fetchState.calls.some((call) => call.url === '/processing/presets' && call.method === 'POST')).toBe(false);
    });

    it('rejects malformed, wrong-version, wrong-operation, and forbidden-field settings files in-dialog', async () => {
      const fixture = buildConvertRoot(doc);
      enhanceProcessingDialogs(doc);
      await openDialog(fixture);
      const files = [
        'not-json',
        JSON.stringify({ creatorcrate: 'processing-preset', version: 1, operationType: 'convert', presets: [] }),
        JSON.stringify({ creatorcrate: 'processing-presets', version: 2, operationType: 'convert', presets: [] }),
        JSON.stringify({ creatorcrate: 'processing-presets', version: 1, operationType: 'watermark', presets: [] }),
        JSON.stringify({ creatorcrate: 'processing-presets', version: 1, operationType: 'convert', presets: [
          { displayName: 'Bad', config: { format: 'webp', originalHandling: 'keep', projectId: 1 } },
        ] }),
      ];

      for (const content of files) {
        fixture.preset.importInput.files = [{ text: async () => content }];
        fixture.preset.importInput.dispatch('change', { target: fixture.preset.importInput });
        await flush();
        expect(fixture.footer.error.hidden).toBe(false);
        expect(fixture.footer.errorText.textContent).not.toContain('SELECT ');
        expect(fixture.footer.errorText.textContent).not.toMatch(/[A-Za-z]:\\/);
      }
      expect(fixture.preset.select.value).toBe('');
      expect(fetchState.calls.some((call) => call.url === '/processing/presets/import' && call.method === 'POST')).toBe(false);
    });

    it('saves the current form as a new preset, selects it, refreshes the selector, and leaves the form unchanged', async () => {
      const fixture = buildConvertRoot(doc);
      enhanceProcessingDialogs(doc);
      await openDialog(fixture);

      fixture.quality.value = '77';
      fixture.preset.saveBtn.dispatch('click');
      await flush();
      expect(fixture.preset.nameForm.hidden).toBe(false);

      fixture.preset.nameInput.value = 'My Convert Preset';
      fixture.preset.nameForm.dispatch('submit', { target: fixture.preset.nameForm });
      await flush();

      const createCall = fetchState.calls.find((c) => c.url === '/processing/presets' && c.method === 'POST');
      expect(createCall.body).toEqual({
        operationType: 'convert',
        displayName: 'My Convert Preset',
        config: { format: 'webp', quality: 77, originalHandling: 'keep' },
      });
      // Payload safety: no runtime/scope-only keys ever leave the client.
      const forbidden = ['projectId', 'assetIds', 'categoryId', 'directory', 'recursive', 'scope'];
      forbidden.forEach((key) => expect(Object.keys(createCall.body)).not.toContain(key));
      expect(Object.keys(createCall.body.config)).not.toContain('scope');

      expect(fixture.preset.select.value).toBe('100');
      expect(fixture.preset.select.options.some((o) => o.value === '100' && o.textContent === 'My Convert Preset')).toBe(true);
      expect(fixture.quality.value).toBe('77');
      expect(fixture.preset.modified.hidden).toBe(true);
      expect(fixture.preset.nameForm.hidden).toBe(true);
      expect(fixture.preset.updateBtn.disabled).toBe(false);
      expect(fixture.preset.renameBtn.disabled).toBe(false);
      expect(fixture.preset.deleteBtn.disabled).toBe(false);
    });

    it('marks Modified from preset after editing a field, and Update persists the change while keeping the same preset selected', async () => {
      const fixture = buildConvertRoot(doc);
      fetchState.seed({ id: 5, operationType: 'convert', displayName: 'WebP 85', config: { format: 'webp', quality: 85, originalHandling: 'keep' }, watermarkId: null });
      enhanceProcessingDialogs(doc);
      await openDialog(fixture);

      fixture.preset.select.value = '5';
      fixture.preset.select.dispatch('change', { target: fixture.preset.select });
      expect(fixture.quality.value).toBe('85');
      expect(fixture.preset.modified.hidden).toBe(true);
      expect(fixture.preset.updateBtn.disabled).toBe(false);

      // Simulate a prior successful Preview so we can prove it gets invalidated.
      fixture.root.__ccPreviewValid = true;
      fixture.footer.applyBtn.disabled = false;

      fixture.quality.value = '60';
      fixture.quality.dispatch('change', { target: fixture.quality });
      expect(fixture.preset.modified.hidden).toBe(false);
      expect(fixture.footer.applyBtn.disabled).toBe(true);

      fixture.preset.updateBtn.dispatch('click');
      await flush();

      const replaceCall = fetchState.calls.find((c) => c.url === '/processing/presets/5/replace');
      expect(replaceCall.body).toEqual({ config: { format: 'webp', quality: 60, originalHandling: 'keep' } });
      expect(fixture.preset.select.value).toBe('5');
      expect(fixture.preset.modified.hidden).toBe(true);
      expect(fetchState.presets.get('5').config.quality).toBe(60);
    });

    it('renames the selected preset and updates the selector label immediately, remaining selected', async () => {
      const fixture = buildConvertRoot(doc);
      fetchState.seed({ id: 5, operationType: 'convert', displayName: 'Old name', config: { format: 'webp', quality: 85, originalHandling: 'keep' }, watermarkId: null });
      enhanceProcessingDialogs(doc);
      await openDialog(fixture);

      fixture.preset.select.value = '5';
      fixture.preset.select.dispatch('change', { target: fixture.preset.select });

      fixture.preset.renameBtn.dispatch('click');
      expect(fixture.preset.nameForm.hidden).toBe(false);
      expect(fixture.preset.nameInput.value).toBe('Old name');

      fixture.preset.nameInput.value = 'New name';
      fixture.preset.nameForm.dispatch('submit', { target: fixture.preset.nameForm });
      await flush();

      const renameCall = fetchState.calls.find((c) => c.url === '/processing/presets/5/rename');
      expect(renameCall.body).toEqual({ displayName: 'New name' });
      expect(fixture.preset.select.value).toBe('5');
      expect(fixture.preset.select.options.find((o) => o.value === '5').textContent).toBe('New name');
    });

    it('sends nothing unkeyed when the creation controller cannot run, keeping the draft', async () => {
      const fixture = buildConvertRoot(doc);
      fixture.preset.nameForm.removeAttribute('data-creation-operation');
      fixture.preset.importBtn.removeAttribute('data-creation-operation');
      enhanceProcessingDialogs(doc);
      await openDialog(fixture);

      fixture.preset.saveBtn.dispatch('click');
      await flush();
      fixture.preset.nameInput.value = 'Kept draft';
      fixture.preset.nameForm.dispatch('submit', { target: fixture.preset.nameForm });
      await flush();
      expect(fixture.footer.errorText.textContent).toContain('Nothing was sent');
      expect(fixture.preset.nameForm.hidden).toBe(false);
      expect(fixture.preset.nameInput.value).toBe('Kept draft');

      fixture.preset.importInput.files = [{
        text: async () => JSON.stringify({ creatorcrate: 'processing-presets', version: 1, operationType: 'convert', presets: [] }),
      }];
      fixture.preset.importInput.dispatch('change', { target: fixture.preset.importInput });
      await flush();
      expect(fixture.footer.errorText.textContent).toContain('Nothing was sent');
      expect(fetchState.calls.some((call) => call.method === 'POST'
        && ['/creation-operations', '/processing/presets', '/processing/presets/import'].includes(call.url))).toBe(false);
    });

    it('cleanly reports a duplicate preset name inside the dialog, without alert()', async () => {
      const fixture = buildConvertRoot(doc);
      fetchState.seed({ id: 5, operationType: 'convert', displayName: 'Taken', config: { format: 'webp', quality: 85, originalHandling: 'keep' }, watermarkId: null });
      const alertSpy = vi.fn();
      vi.stubGlobal('alert', alertSpy);
      enhanceProcessingDialogs(doc);
      await openDialog(fixture);

      fixture.preset.saveBtn.dispatch('click');
      fixture.preset.nameInput.value = 'Taken';
      fixture.preset.nameForm.dispatch('submit', { target: fixture.preset.nameForm });
      await flush();

      expect(alertSpy).not.toHaveBeenCalled();
      expect(fixture.footer.error.hidden).toBe(false);
      expect(fixture.footer.errorText.textContent).toContain('already exists');
      expect(fixture.footer.errorText.textContent).not.toMatch(/[A-Za-z]:\\/);
      expect(fixture.footer.errorText.textContent).not.toContain('SELECT ');
    });

    it('opens the shared Delete preset dialog once, blocks mutations while pending, and restores Delete focus on cancel', async () => {
      const fixture = buildConvertRoot(doc);
      const confirmation = attachSharedConfirmationDialog(doc);
      fetchState.seed({ id: 5, operationType: 'convert', displayName: 'Doomed', config: { format: 'webp', quality: 85, originalHandling: 'keep' }, watermarkId: null });
      const nativeConfirm = vi.fn();
      doc.defaultView.confirm = nativeConfirm;
      enhanceAppDialogs(doc);
      enhanceProcessingDialogs(doc);
      await openDialog(fixture);

      fixture.preset.select.value = '5';
      fixture.preset.select.dispatch('change', { target: fixture.preset.select });
      fixture.preset.deleteBtn.dispatch('click');
      fixture.preset.deleteBtn.dispatch('click');
      fixture.preset.updateBtn.dispatch('click');
      await flush();

      expect(nativeConfirm).not.toHaveBeenCalled();
      expect(confirmation.dialog.showModal).toHaveBeenCalledTimes(1);
      expect(confirmation.title.textContent).toBe('Delete preset');
      expect(confirmation.confirm.textContent).toBe('Delete preset');
      expect(confirmation.message.textContent).toBe('Delete the preset "Doomed"? This does not delete Watermarks, scale maps, or generated files.');
      expect(fetchState.calls.some((call) => call.url === '/processing/presets/5/replace')).toBe(false);

      confirmation.cancel.dispatch('click');
      await flush();

      expect(fetchState.calls.some((call) => call.url === '/processing/presets/5/delete')).toBe(false);
      expect(fixture.root.__ccPresetBusy).toBe(false);
      expect(fixture.preset.deleteBtn.focused).toBe(true);
    });

    it('deletes the captured preset exactly once after confirmation and focuses the enhanced selector', async () => {
      const fixture = buildConvertRoot(doc);
      const confirmation = attachSharedConfirmationDialog(doc);
      const dropdownSummary = attachEnhancedPresetDropdown(fixture);
      fetchState.seed({ id: 5, operationType: 'convert', displayName: 'Doomed', config: { format: 'webp', quality: 85, originalHandling: 'keep' }, watermarkId: null });
      fetchState.seed({ id: 6, operationType: 'convert', displayName: 'Keep me', config: { format: 'png', quality: 72, originalHandling: 'keep' }, watermarkId: null });
      enhanceAppDialogs(doc);
      enhanceProcessingDialogs(doc);
      await openDialog(fixture);

      fixture.preset.select.value = '5';
      fixture.preset.select.dispatch('change', { target: fixture.preset.select });
      fixture.quality.value = '42';
      fixture.quality.dispatch('change', { target: fixture.quality });
      fixture.root.__ccPreviewValid = true;
      fixture.footer.applyBtn.disabled = false;
      fixture.preset.deleteBtn.dispatch('click');
      await flush();

      fixture.preset.select.value = '6';
      fixture.preset.select.dispatch('change', { target: fixture.preset.select });
      fixture.preset.updateBtn.dispatch('click');
      confirmation.confirm.dispatch('click');
      await flush();

      expect(fetchState.calls.filter((call) => call.url === '/processing/presets/5/delete')).toHaveLength(1);
      expect(fetchState.calls.some((call) => call.url === '/processing/presets/6/delete')).toBe(false);
      expect(fetchState.calls.some((call) => call.url === '/processing/presets/6/replace')).toBe(false);
      expect(fixture.root.__ccPresetBusy).toBe(false);
      expect(fixture.preset.select.value).toBe('');
      expect(fixture.quality.value).toBe('42');
      expect(fixture.preset.modified.hidden).toBe(true);
      expect(fixture.footer.applyBtn.disabled).toBe(true);
      expect(fixture.preset.updateBtn.disabled).toBe(true);
      expect(fixture.preset.renameBtn.disabled).toBe(true);
      expect(fixture.preset.deleteBtn.disabled).toBe(true);
      expect(dropdownSummary.focused).toBe(true);
      expect(fixture.preset.select.focused).not.toBe(true);
    });

    it('clears preset busy state when the confirmed deletion fails', async () => {
      const fixture = buildConvertRoot(doc);
      const confirmation = attachSharedConfirmationDialog(doc);
      fetchState.seed({ id: 5, operationType: 'convert', displayName: 'Doomed', config: { format: 'webp', quality: 85, originalHandling: 'keep' }, watermarkId: null });
      enhanceAppDialogs(doc);
      enhanceProcessingDialogs(doc);
      await openDialog(fixture);
      fixture.preset.select.value = '5';
      fixture.preset.select.dispatch('change', { target: fixture.preset.select });
      fixture.preset.deleteBtn.dispatch('click');
      await flush();
      fetchState.fetchMock.mockImplementationOnce(async () => ({
        ok: false,
        status: 500,
        json: async () => ({ ok: false, error: { message: 'Could not delete preset.' } }),
      }));
      confirmation.confirm.dispatch('click');
      await flush();

      expect(fixture.root.__ccPresetBusy).toBe(false);
      expect(fixture.footer.error.hidden).toBe(false);
      expect(fetchState.presets.has('5')).toBe(true);
    });
  });

  describe('Workflow prompt dialog', () => {
    function addRule(fixture, side, { type, text, search, replacement }) {
      fixture.sides[side].addButton.dispatch('click');
      const row = fixture.sides[side].list.children[fixture.sides[side].list.children.length - 1];
      const operation = row.querySelector('[data-processing-rule-operation]');
      operation.value = type;
      operation.dispatch('change', { target: operation });
      if (type === 'replace') {
        row.querySelector('[data-processing-rule-search]').value = search ?? '';
        row.querySelector('[data-processing-rule-replacement]').value = replacement ?? '';
      } else {
        row.querySelector('[data-processing-rule-text]').value = text ?? '';
      }
      return row;
    }

    it('round-trips Remove/Replace(empty search)/Prepend/Append rules through save, load, and update', async () => {
      const fixture = buildWorkflowRoot(doc);
      enhanceProcessingDialogs(doc);
      await openDialog(fixture);

      // Dialog-open seeds one placeholder empty-Remove row per side so the
      // list is never confusingly blank; clear those before adding our own.
      fixture.sides.positive.list.children.slice().forEach((row) => row.remove());
      fixture.sides.negative.list.children.slice().forEach((row) => row.remove());

      addRule(fixture, 'positive', { type: 'remove', text: 'masterwork, ' });
      addRule(fixture, 'positive', { type: 'replace', search: '', replacement: 'new lora' });
      addRule(fixture, 'negative', { type: 'prepend', text: 'extra abs, ' });
      addRule(fixture, 'negative', { type: 'append', text: ', low quality' });

      fixture.preset.saveBtn.dispatch('click');
      fixture.preset.nameInput.value = 'My Workflow Preset';
      fixture.preset.nameForm.dispatch('submit', { target: fixture.preset.nameForm });
      await flush();

      const expectedConfig = {
        positive: { rules: [{ type: 'remove', text: 'masterwork, ' }, { type: 'replace', search: '', replacement: 'new lora' }] },
        negative: { rules: [{ type: 'prepend', text: 'extra abs, ' }, { type: 'append', text: ', low quality' }] },
      };
      const createCall = fetchState.calls.find((c) => c.url === '/processing/presets' && c.method === 'POST');
      expect(createCall.body).toEqual({ operationType: 'workflow-prompt', displayName: 'My Workflow Preset', config: expectedConfig });

      // Reload it into a fresh dialog instance and verify identical structured rules.
      const reload = buildWorkflowRoot(doc);
      enhanceProcessingDialogs(doc);
      await openDialog(reload);
      reload.preset.select.value = '100';
      reload.preset.select.dispatch('change', { target: reload.preset.select });

      const collectSide = (fixtureRef, side) => fixtureRef.sides[side].list.children.map((row) => {
        const type = row.querySelector('[data-processing-rule-operation]').value;
        if (type === 'replace') {
          return { type, search: row.querySelector('[data-processing-rule-search]').value, replacement: row.querySelector('[data-processing-rule-replacement]').value };
        }
        return { type, text: row.querySelector('[data-processing-rule-text]').value };
      });
      expect(collectSide(reload, 'positive')).toEqual(expectedConfig.positive.rules);
      expect(collectSide(reload, 'negative')).toEqual(expectedConfig.negative.rules);
      const restoredReplace = reload.sides.positive.list.children[1];
      expect(restoredReplace.querySelector('[data-processing-rule-operation]').value).toBe('replace');
      expect(restoredReplace.querySelector('[data-cc-dropdown-summary-current]').textContent).toBe('Replace');

      // Modify and Update: change the prepend rule's text.
      reload.sides.negative.list.children[0].querySelector('[data-processing-rule-text]').value = 'changed abs, ';
      reload.sides.negative.list.children[0].querySelector('[data-processing-rule-text]').dispatch('change', { target: reload.sides.negative.list.children[0].querySelector('[data-processing-rule-text]') });
      expect(reload.preset.modified.hidden).toBe(false);

      reload.preset.updateBtn.dispatch('click');
      await flush();
      const replaceCall = fetchState.calls.find((c) => c.url === '/processing/presets/100/replace');
      expect(replaceCall.body.config.negative.rules[0]).toEqual({ type: 'prepend', text: 'changed abs, ' });
      expect(Object.keys(replaceCall.body)).not.toContain('scope');
    });

    it('creates native operation-select rows with unique dropdown IDs and references', async () => {
      const fixture = buildWorkflowRoot(doc);
      enhanceProcessingDialogs(doc);
      await openDialog(fixture);
      fixture.sides.positive.list.children.slice().forEach((row) => row.remove());

      const first = addRule(fixture, 'positive', { type: 'prepend', text: 'first' });
      const second = addRule(fixture, 'positive', { type: 'replace', search: 'old', replacement: 'new' });

      expect(first.querySelector('[data-processing-rule-operation]')).toBeTruthy();
      expect(first.querySelector('[data-processing-rule-type]').tagName).toBe('DIV');
      expect(first.querySelector('[data-processing-rule-text]').hidden).toBe(false);
      expect(second.querySelector('[data-processing-rule-text]').hidden).toBe(true);
      expect(second.querySelector('[data-processing-rule-search]').hidden).toBe(false);
      expect(second.querySelector('[data-processing-rule-replacement]').hidden).toBe(false);

      const firstIds = first.querySelectorAll('[id]').map((element) => element.id);
      const secondIds = second.querySelectorAll('[id]').map((element) => element.id);
      expect(new Set([...firstIds, ...secondIds]).size).toBe(firstIds.length + secondIds.length);

      [first, second].forEach((row) => {
        row.querySelectorAll('[for], [aria-controls]').forEach((element) => {
          element.getAttribute(element.hasAttribute('for') ? 'for' : 'aria-controls')
            .split(/\s+/)
            .forEach((id) => expect(row.querySelector(`#${id}`)).toBeTruthy());
        });
      });
    });

    it('keeps each native operation select independent when a later row changes', async () => {
      const fixture = buildWorkflowRoot(doc);
      enhanceProcessingDialogs(doc);
      await openDialog(fixture);
      fixture.sides.positive.list.children.slice().forEach((row) => row.remove());

      const first = addRule(fixture, 'positive', { type: 'prepend', text: 'first' });
      const second = addRule(fixture, 'positive', { type: 'append', text: 'second' });
      const secondOperation = second.querySelector('[data-processing-rule-operation]');
      secondOperation.value = 'remove';
      secondOperation.dispatch('change', { target: secondOperation });

      fixture.preset.saveBtn.dispatch('click');
      fixture.preset.nameInput.value = 'Independent operations';
      fixture.preset.nameForm.dispatch('submit', { target: fixture.preset.nameForm });
      await flush();

      const createCall = fetchState.calls.find((call) => call.url === '/processing/presets' && call.method === 'POST');
      expect(first.querySelector('[data-processing-rule-operation]').value).toBe('prepend');
      expect(createCall.body.config.positive.rules).toEqual([
        { type: 'prepend', text: 'first' },
        { type: 'remove', text: 'second' },
      ]);
    });

    it('exports all Workflow rules faithfully, including order and an empty Replace search', async () => {
      let exportedBlob;
      vi.stubGlobal('URL', {
        createObjectURL: vi.fn((blob) => { exportedBlob = blob; return 'blob:creatorcrate-workflow'; }),
        revokeObjectURL: vi.fn(),
      });
      const fixture = buildWorkflowRoot(doc);
      fetchState.seed({
        id: 11, operationType: 'workflow-prompt', displayName: 'Workflow portable',
        config: {
          positive: [
            { type: 'remove', text: 'masterwork, ' },
            { type: 'replace', search: '', replacement: 'new lora' },
          ],
          negative: [
            { type: 'prepend', text: 'extra abs, ' },
            { type: 'append', text: ', low quality' },
          ],
        }, watermarkId: null,
      });
      fetchState.seed({
        id: 12, operationType: 'workflow-prompt', displayName: 'Workflow second',
        config: {
          positive: [{ type: 'append', text: 'positive' }],
          negative: [{ type: 'remove', text: 'negative' }],
        }, watermarkId: null,
      });
      enhanceProcessingDialogs(doc);
      await openDialog(fixture);
      fixture.preset.select.value = '11';
      fixture.preset.select.dispatch('change', { target: fixture.preset.select });
      fixture.preset.exportBtn.dispatch('click');
      await flush();

      const exported = JSON.parse(await exportedBlob.text());
      expect(exported).toMatchObject({
        creatorcrate: 'processing-presets',
        version: 2,
        operationType: 'workflow-prompt',
      });
      expect(exported.presets).toHaveLength(2);
      expect(exported.presets[0].config).toEqual({
        positive: [
          { type: 'remove', text: 'masterwork, ' },
          { type: 'replace', search: '', replacement: 'new lora' },
        ],
        negative: [
          { type: 'prepend', text: 'extra abs, ' },
          { type: 'append', text: ', low quality' },
        ],
      });
      expect(exported.presets[1]).toEqual({
        displayName: 'Workflow second',
        config: {
          positive: [{ type: 'append', text: 'positive' }],
          negative: [{ type: 'remove', text: 'negative' }],
        },
      });

      const imported = buildWorkflowRoot(doc);
      enhanceProcessingDialogs(doc);
      await openDialog(imported);
      imported.preset.importInput.files = [{ text: async () => JSON.stringify(exported) }];
      imported.preset.importInput.dispatch('change', { target: imported.preset.importInput });
      await flush();
      expect(imported.preset.select.value).toBe('');
      expect(imported.preset.select.options.some((o) => o.textContent === 'Workflow portable')).toBe(true);
      expect(fetchState.calls.some((call) => call.url === '/processing/presets/import' && call.method === 'POST')).toBe(true);
    });
  });

  describe('Watermark dialog', () => {
    it('applies the present global default without dirtying the preset and persists only when requested', async () => {
      fetchState.candidates.push({ id: 8, filename: 'benji.png', relativePath: 'benji.png' });
      fetchState.setDefaultWatermarkId(7);
      const fixture = buildWatermarkRoot(doc);
      enhanceProcessingDialogs(doc);

      expect(fixture.setDefaultButton.disabled).toBe(true);
      await openDialog(fixture);
      expect(fixture.watermarkSelect.value).toBe('7');
      expect(fixture.defaultStatus.hidden).toBe(false);
      expect(fixture.defaultStatus.textContent).toBe('Default Watermark');
      expect(fixture.setDefaultButton.disabled).toBe(true);

      fixture.watermarkSelect.value = '8';
      fixture.watermarkSelect.dispatch('change', { target: fixture.watermarkSelect });
      expect(fixture.setDefaultButton.disabled).toBe(false);
      fixture.root.__ccDirty = false;
      fixture.footer.applyBtn.disabled = false;
      fixture.setDefaultButton.dispatch('click', { target: fixture.setDefaultButton });
      await flush();

      expect(fetchState.calls).toContainEqual({
        url: '/processing/watermarks/default', method: 'POST', body: { watermarkId: 8 },
      });
      expect(fixture.root.__ccDirty).toBe(false);
      expect(fixture.footer.applyBtn.disabled).toBe(false);
      expect(fixture.setDefaultButton.disabled).toBe(true);
      expect(fixture.defaultStatus.textContent).toBe('Default Watermark');
    });
    it('shows format-dependent settings from all three output slots while preserving values', async () => {
      const fixture = buildWatermarkRoot(doc);
      enhanceProcessingDialogs(doc);
      await openDialog(fixture);
      syncWatermarkFormatSettings(fixture.root);

      expect(fixture.jpegBackground.hidden).toBe(true);
      expect(fixture.webpLossless.hidden).toBe(true);
      expect(fixture.quality.hidden).toBe(true);

      fixture.primaryFormat.value = 'jpeg';
      fixture.primaryFormat.dispatch('change', { target: fixture.primaryFormat });
      expect(fixture.jpegBackground.hidden).toBe(false);
      expect(fixture.webpLossless.hidden).toBe(true);
      expect(fixture.quality.hidden).toBe(false);

      fixture.jpegBackground.value = 'lavender';
      fixture.quality.value = '73';
      fixture.primaryFormat.value = 'png';
      fixture.primaryFormat.dispatch('change', { target: fixture.primaryFormat });
      expect(fixture.jpegBackground.hidden).toBe(true);
      expect(fixture.quality.hidden).toBe(true);
      expect(fixture.jpegBackground.value).toBe('lavender');
      expect(fixture.quality.value).toBe('73');

      fixture.secondaryFormat.value = 'jpeg';
      fixture.secondaryFormat.dispatch('change', { target: fixture.secondaryFormat });
      expect(fixture.jpegBackground.hidden).toBe(false);
      expect(fixture.quality.hidden).toBe(false);
      fixture.secondaryFormat.value = 'none';
      fixture.secondaryFormat.dispatch('change', { target: fixture.secondaryFormat });

      fixture.resizedFormat.value = 'jpeg';
      fixture.resizedFormat.dispatch('change', { target: fixture.resizedFormat });
      expect(fixture.jpegBackground.hidden).toBe(false);
      expect(fixture.quality.hidden).toBe(false);
      fixture.resizedFormat.value = 'none';
      fixture.resizedFormat.dispatch('change', { target: fixture.resizedFormat });

      fixture.secondaryFormat.value = 'webp';
      fixture.secondaryFormat.dispatch('change', { target: fixture.secondaryFormat });
      expect(fixture.webpLossless.hidden).toBe(false);
      expect(fixture.quality.hidden).toBe(false);
      fixture.webpLossless.checked = true;
      fixture.webpLossless.dispatch('change', { target: fixture.webpLossless });
      expect(fixture.quality.hidden).toBe(true);
      expect(fixture.quality.value).toBe('73');
      fixture.webpLossless.checked = false;
      fixture.webpLossless.dispatch('change', { target: fixture.webpLossless });
      expect(fixture.quality.hidden).toBe(false);
    });

    it('loads and replaces the singleton Scale Map, invalidating Watermark Preview', async () => {
      const watermark = buildWatermarkRoot(doc);
      const manage = buildManageScaleMapRoot(doc);
      enhanceProcessingDialogs(doc);
      await openDialog(manage);

      expect(fetchState.calls.some((call) => call.url === '/processing/scale-map' && call.method === 'GET')).toBe(true);
      const [width, height, scale] = manage.rows.children[0].querySelectorAll('input');
      expect([width.value, height.value, scale.value]).toEqual(['1024', '1024', '0.37']);
      watermark.root.__ccPreviewValid = true;
      watermark.footer.applyBtn.disabled = false;
      width.value = '1024';
      height.value = '1024';
      scale.value = '0.4';
      manage.save.dispatch('click');
      await flush();

      expect(fetchState.getScaleMap()).toEqual({ '1024x1024': 0.4, default: 0.1 });
      expect(watermark.root.__ccPreviewValid).toBe(false);
      expect(watermark.footer.applyBtn.disabled).toBe(true);
      expect(manage.status.textContent).toContain('Preview has been invalidated');
    });

    it('exports all Watermark settings without runtime Watermark, path, or Scale Map state', async () => {
      let exportedBlob;
      vi.stubGlobal('URL', {
        createObjectURL: vi.fn((blob) => { exportedBlob = blob; return 'blob:creatorcrate-watermark'; }),
        revokeObjectURL: vi.fn(),
      });
      const fixture = buildWatermarkRoot(doc);
      fetchState.seed({
        id: 12, operationType: 'watermark', displayName: 'Patreon',
        config: {
          mode: 'patreon', position: 'bl', outputFormat: 'png', quality: 90, maxDimension: null,
          watermarkAssetId: 77, watermarkId: 88, scaleMapId: 99, outputDirectory: 'project-output',
        }, watermarkId: 88,
      });
      fetchState.seed({
        id: 13, operationType: 'watermark', displayName: 'Social',
        config: { mode: 'social', position: 'br', outputFormat: 'jpg', quality: 80, singleSuffix: '_legacy', watermarkId: 89, scaleMapId: 100 },
        watermarkId: 89,
      });
      enhanceProcessingDialogs(doc);
      await openDialog(fixture);
      fixture.preset.select.value = '12';
      fixture.preset.select.dispatch('change', { target: fixture.preset.select });
      fixture.preset.exportBtn.dispatch('click');
      await flush();

      expect(exportedBlob, fixture.footer.errorText.textContent).toBeTruthy();
      const exported = JSON.parse(await exportedBlob.text());
      expect(exported).toMatchObject({
        creatorcrate: 'processing-presets', version: 1, operationType: 'watermark',
      });
      expect(exported.presets).toHaveLength(2);
      expect(exported.presets[0].displayName).toBe('Patreon');
      expect(exported.presets[0].config).not.toHaveProperty('watermarkAssetId');
      expect(exported.presets[0].config).not.toHaveProperty('watermarkId');
      expect(exported.presets[0].config).not.toHaveProperty('scaleMapId');
      expect(exported.presets[0].config).not.toHaveProperty('scaleMap');
      expect(exported.presets[0].config).not.toHaveProperty('outputDirectory');
      expect(exported.presets[0].config).not.toHaveProperty('outputDir');
      expect(exported.presets[0].config).not.toHaveProperty('outputCategoryId');
      expect(exported.presets[0].config.outputCategorySlug).toBe('project-output');
      expect(exported.presets[1]).toEqual({
        displayName: 'Social',
        config: { mode: 'social', position: 'br', primaryFormat: 'jpeg', secondaryFormat: null, resizedFormat: null, quality: 80, unresizedSuffix: '_legacy' },
      });
      expect(exported.presets[1].config).not.toHaveProperty('singleSuffix');
      expect(exported.presets[1].config).not.toHaveProperty('suffix');
      expect(exported).not.toHaveProperty('projectId');
      expect(exported).not.toHaveProperty('systemKey');
    });

    it('loads legacy singleSuffix configs into the canonical unresized field', async () => {
      const fixture = buildWatermarkRoot(doc);
      fetchState.seed({
        id: 14, operationType: 'watermark', displayName: 'Legacy suffix',
        config: { mode: 'custom', outputFormat: 'png', singleSuffix: '_legacy' },
        watermarkId: null,
      });
      enhanceProcessingDialogs(doc);
      await openDialog(fixture);

      fixture.preset.select.value = '14';
      fixture.preset.select.dispatch('change', { target: fixture.preset.select });
      await flush();

      expect(fixture.unresizedSuffix.value).toBe('_legacy');
      expect(fixture.resizedSuffix.value).toBe('');
    });

    it('rejects the removed single-preset and embedded Scale Map format without mutation', async () => {
      const fixture = buildWatermarkRoot(doc);
      enhanceProcessingDialogs(doc);
      await openDialog(fixture);
      fixture.watermarkSelect.value = '7';
      fixture.watermarkSelect.dispatch('change', { target: fixture.watermarkSelect });

      fixture.preset.importInput.files = [{
        text: async () => JSON.stringify({
          creatorcrate: 'processing-preset', version: 1, operationType: 'watermark', displayName: 'Portable',
          config: { mode: 'custom', position: 'bl', outputFormat: 'png', quality: 90 },
          scaleMap: { displayName: 'Portable map', definition: { '1920x1080': 0.22, default: 0.1 } },
        }),
      }];
      fixture.preset.importInput.dispatch('change', { target: fixture.preset.importInput });
      await flush();

      expect(fixture.preset.select.value).toBe('');
      expect(fixture.watermarkSelect.value).toBe('7');
      expect(fixture.footer.error.hidden).toBe(false);
      expect(fixture.footer.status.textContent).not.toContain('imported');
      expect(fetchState.calls.some((call) => call.url === '/processing/presets/import' && call.method === 'POST')).toBe(false);
      expect(fetchState.calls.some((call) => call.url === '/processing/scale-map/replace')).toBe(false);
    });

    it('excludes runtime Watermark and Scale Map bindings from preset Save/Update', async () => {
      const fixture = buildWatermarkRoot(doc);
      enhanceProcessingDialogs(doc);
      await openDialog(fixture);

      fixture.watermarkSelect.value = '7';

      fixture.preset.saveBtn.dispatch('click');
      fixture.preset.nameInput.value = 'My Watermark Preset';
      fixture.preset.nameForm.dispatch('submit', { target: fixture.preset.nameForm });
      await flush();

      const createCall = fetchState.calls.find((c) => c.url === '/processing/presets' && c.method === 'POST');
      expect(createCall.body.operationType).toBe('watermark');
      expect(createCall.body).not.toHaveProperty('scaleMapId');
      expect(createCall.body).not.toHaveProperty('watermarkAssetId');
      expect(createCall.body).not.toHaveProperty('watermarkId');
      expect(createCall.body.config).not.toHaveProperty('watermarkAssetId');
      expect(createCall.body.config).not.toHaveProperty('watermarkId');
      expect(createCall.body.config).not.toHaveProperty('scaleMapId');
      expect(createCall.body.config).toMatchObject({
        mode: 'custom',
        position: 'bl',
        marginRatio: 0.02,
        maxDimension: 1100,
        primaryFormat: 'png',
        secondaryFormat: null,
        resizedFormat: null,
        unresizedSuffix: '_wm',
        resizedSuffix: '_lq_wm',
      });
      ['outputFormat', 'alsoUnresized', 'additionalFormats', 'additionalFormatsResized']
        .forEach((key) => expect(createCall.body.config).not.toHaveProperty(key));
      [
        'makeArchives', 'archiveIncludeResized', 'replaceExistingArchives', 'archiveFormat',
        'zipJpgQuality', 'zipWebpQuality', 'setName', 'archivePrefix', 'zipBaseName',
        'makeCbz', 'cbzJpgQuality', 'cbzPrefix', 'cbzFrom',
      ].forEach((key) => expect(createCall.body.config).not.toHaveProperty(key));
      const forbidden = ['projectId', 'assetIds', 'categoryId', 'directory', 'recursive', 'scope'];
      forbidden.forEach((key) => expect(Object.keys(createCall.body)).not.toContain(key));
    });

    it('keeps global Watermark selection runtime-only and does not mark the preset modified', async () => {
      const fixture = buildWatermarkRoot(doc);
      fetchState.seed({
        id: 6, operationType: 'watermark', displayName: 'Social Watermark',
        config: { mode: 'social', position: 'bl', marginRatio: 0.02, maxDimension: 1100, outputFormat: 'png', unresizedSuffix: '_wm', resizedSuffix: '_lq_wm', makeArchives: false, makeCbz: false, archiveFormat: 'zip', archivePrefix: '', alsoUnresized: false, deleteSource: true, additionalFormats: [] },
        watermarkId: null,
      });
      enhanceProcessingDialogs(doc);
      await openDialog(fixture);

      fixture.preset.select.value = '6';
      fixture.preset.select.dispatch('change', { target: fixture.preset.select });
      expect(fixture.watermarkSelect.value).toBe('');
      expect(fixture.preset.modified.hidden).toBe(true);

      fixture.watermarkSelect.value = '7';
      fixture.watermarkSelect.dispatch('change', { target: fixture.watermarkSelect });
      expect(fixture.preset.modified.hidden).toBe(true);

      fixture.preset.updateBtn.dispatch('click');
      await flush();
      const replaceCall = fetchState.calls.find((c) => c.url === '/processing/presets/6/replace');
      expect(replaceCall.body).not.toHaveProperty('scaleMapId');
      expect(replaceCall.body).not.toHaveProperty('watermarkAssetId');
      expect(replaceCall.body).not.toHaveProperty('watermarkId');
      expect(replaceCall.body.config).toMatchObject({
        makeArchives: false,
        makeCbz: false,
        archiveFormat: 'zip',
        archivePrefix: '',
      });
      expect(fetchState.presets.get('6').watermarkId).toBeNull();
    });

    it('uses watermarkId for custom Preview and Apply payloads', async () => {
      const fixture = buildWatermarkRoot(doc);
      enhanceProcessingDialogs(doc);
      await openDialog(fixture);

      fixture.watermarkSelect.value = '7';
      fixture.watermarkSelect.dispatch('change', { target: fixture.watermarkSelect });
      fixture.footer.previewBtn.dispatch('click');
      await flush();

      const previewCall = fetchState.calls.find((c) => c.url === '/projects/1/assets/processing/watermark/plan');
      expect(previewCall.body.options.watermarkId).toBe(7);
      expect(previewCall.body.options).not.toHaveProperty('watermarkAssetId');
      expect(previewCall.body.options).not.toHaveProperty('scaleMapId');
      expect(fixture.footer.applyBtn.disabled).toBe(false);

      fixture.footer.applyBtn.dispatch('click');
      await flush();
      const applyCall = fetchState.calls.find((c) => c.url === '/projects/1/assets/processing/watermark/apply');
      expect(applyCall.body.options.watermarkId).toBe(7);
      expect(applyCall.body.options).not.toHaveProperty('watermarkAssetId');
    });

    it('keeps the Plan and displays a Blob-backed Watermark image preview that is revoked on invalidation', async () => {
      const createObjectURL = vi.fn(() => 'blob:watermark-preview');
      const revokeObjectURL = vi.fn();
      vi.stubGlobal('URL', { createObjectURL, revokeObjectURL });
      const fixture = buildWatermarkRoot(doc);
      enhanceProcessingDialogs(doc);
      await openDialog(fixture);

      fixture.watermarkSelect.value = '7';
      fixture.watermarkSelect.dispatch('change', { target: fixture.watermarkSelect });
      fixture.footer.previewBtn.dispatch('click');
      await flush();

      expect(fixture.footer.plan.hidden).toBe(false);
      expect(fixture.previewSection.hidden).toBe(false);
      expect(fixture.previewImage.src).toBe('blob:watermark-preview');
      expect(fixture.previewImageWrap.hidden).toBe(false);
      expect(fixture.previewSource.textContent).toContain('Previewing source.png');
      expect(fixture.previewSource.textContent).toContain('first eligible asset of 2');
      expect(fetchState.calls.some((call) => call.url === '/projects/1/assets/processing/watermark/preview-image')).toBe(true);

      fixture.outputCategorySlug.value = 'wm-lq';
      fixture.outputCategorySlug.dispatch('change', { target: fixture.outputCategorySlug });
      expect(revokeObjectURL).toHaveBeenCalledWith('blob:watermark-preview');
      expect(fixture.previewSection.hidden).toBe(true);
    });

    it('keeps the active object URL on image load and replaces a decode failure with controlled preview state', async () => {
      const createObjectURL = vi.fn(() => 'blob:watermark-preview');
      const revokeObjectURL = vi.fn();
      vi.stubGlobal('URL', { createObjectURL, revokeObjectURL });
      const fixture = buildWatermarkRoot(doc);
      enhanceProcessingDialogs(doc);
      await openDialog(fixture);

      fixture.watermarkSelect.value = '7';
      fixture.watermarkSelect.dispatch('change', { target: fixture.watermarkSelect });
      fixture.footer.previewBtn.dispatch('click');
      await flush();

      fixture.previewImage.dispatch('load');
      expect(revokeObjectURL).not.toHaveBeenCalled();
      expect(fixture.root.__ccWatermarkPreviewUrl).toBe('blob:watermark-preview');

      fixture.previewImage.dispatch('error');
      expect(revokeObjectURL).toHaveBeenCalledWith('blob:watermark-preview');
      expect(fixture.root.__ccWatermarkPreviewUrl).toBeNull();
      expect(fixture.previewImage.getAttribute('src')).toBeNull();
      expect(fixture.previewImageWrap.hidden).toBe(true);
      expect(fixture.previewState.textContent).toBe('The image preview could not be displayed.');
      expect(fixture.footer.plan.hidden).toBe(false);
    });

    it('invalidates Apply but keeps Preview available across valid Output category changes', async () => {
      const fixture = buildWatermarkRoot(doc);
      enhanceProcessingDialogs(doc);
      await openDialog(fixture);

      fixture.watermarkSelect.value = '7';
      fixture.watermarkSelect.dispatch('change', { target: fixture.watermarkSelect });
      expect(fixture.footer.previewBtn.disabled).toBe(false);
      expect(fixture.footer.applyBtn.disabled).toBe(true);

      fixture.footer.previewBtn.dispatch('click');
      await flush();
      expect(fixture.footer.applyBtn.disabled).toBe(false);

      fixture.outputCategorySlug.value = 'wm-lq';
      fixture.outputCategorySlug.dispatch('change', { target: fixture.outputCategorySlug });
      expect(fixture.root.__ccPreviewValid).toBe(false);
      expect(fixture.footer.applyBtn.disabled).toBe(true);
      expect(fixture.footer.previewBtn.disabled).toBe(false);

      fixture.outputCategorySlug.value = '';
      fixture.outputCategorySlug.dispatch('change', { target: fixture.outputCategorySlug });
      expect(fixture.footer.previewBtn.disabled).toBe(true);

      fixture.outputCategorySlug.value = 'wm';
      fixture.outputCategorySlug.dispatch('change', { target: fixture.outputCategorySlug });
      expect(fixture.footer.previewBtn.disabled).toBe(false);
    });

    it('invalidates Preview when the selected global Watermark changes', async () => {
      const fixture = buildWatermarkRoot(doc);
      enhanceProcessingDialogs(doc);
      await openDialog(fixture);

      fixture.watermarkSelect.value = '7';
      fixture.watermarkSelect.dispatch('change', { target: fixture.watermarkSelect });
      fixture.root.__ccPreviewValid = true;
      fixture.footer.applyBtn.disabled = false;

      fixture.watermarkSelect.value = '';
      fixture.watermarkSelect.dispatch('change', { target: fixture.watermarkSelect });

      expect(fixture.root.__ccPreviewValid).toBe(false);
      expect(fixture.footer.applyBtn.disabled).toBe(true);
      expect(fixture.footer.previewBtn.disabled).toBe(true);
    });

    it('uses the selected global Watermark as runtimeResources for preset Preview', async () => {
      const fixture = buildWatermarkRoot(doc);
      fetchState.seed({
        id: 6, operationType: 'watermark', displayName: 'Social Watermark',
        config: { mode: 'social', position: 'bl', marginRatio: 0.02, maxDimension: 1100, outputFormat: 'png', unresizedSuffix: '_wm', resizedSuffix: '_lq_wm' },
        watermarkId: null,
      });
      enhanceProcessingDialogs(doc);
      await openDialog(fixture);

      fixture.preset.select.value = '6';
      fixture.preset.select.dispatch('change', { target: fixture.preset.select });
      fixture.watermarkSelect.value = '7';
      fixture.watermarkSelect.dispatch('change', { target: fixture.watermarkSelect });
      fixture.footer.previewBtn.dispatch('click');
      await flush();

      const previewCall = fetchState.calls.find((c) => c.url === '/projects/1/assets/processing/watermark/plan');
      expect(previewCall.body.presetId).toBe(6);
      expect(previewCall.body.runtimeResources).toEqual({ watermarkId: 7 });
      expect(previewCall.body).not.toHaveProperty('options');
      expect(previewCall.body.runtimeResources).not.toHaveProperty('watermarkAssetId');
      expect(previewCall.body.runtimeResources).not.toHaveProperty('scaleMapId');
    });

    // The shim's selects have no defaultSelected option, so reset picks the
    // first option ('none'); choosing an output format is a valid user step.
    function chooseCustomOutput(fixture) {
      fixture.primaryFormat.value = 'png';
      fixture.primaryFormat.dispatch('change', { target: fixture.primaryFormat });
      fixture.watermarkSelect.value = '7';
      fixture.watermarkSelect.dispatch('change', { target: fixture.watermarkSelect });
    }

    it('resets the hidden mode to custom with the displayed Custom preset when an idle dialog reopens', async () => {
      const fixture = buildWatermarkRoot(doc);
      fetchState.seed({
        id: 6, operationType: 'watermark', displayName: 'Social Watermark',
        config: { mode: 'social', position: 'bl', marginRatio: 0.02, maxDimension: 1100, outputFormat: 'png', unresizedSuffix: '_wm', resizedSuffix: '_lq_wm' },
        watermarkId: null,
      });
      enhanceProcessingDialogs(doc);
      await openDialog(fixture);
      const mode = fixture.root.querySelector('[data-processing-field="mode"]');

      fixture.preset.select.value = '6';
      fixture.preset.select.dispatch('change', { target: fixture.preset.select });
      expect(mode.value).toBe('social');
      expect(fixture.maxDimension.value).toBe('1100');

      await openDialog(fixture);
      expect(fixture.preset.select.value).toBe('');
      expect(mode.value).toBe('custom');
      expect(fixture.maxDimension.value).toBe('');

      chooseCustomOutput(fixture);
      fixture.footer.previewBtn.dispatch('click');
      await flush();
      const previewCall = fetchState.calls.find((c) => c.url === '/projects/1/assets/processing/watermark/plan');
      expect(previewCall.body).not.toHaveProperty('presetId');
      expect(previewCall.body.options.mode).toBe('custom');
      expect(previewCall.body.options).not.toHaveProperty('maxDimension');
    });

    it('a failed current Preview withdraws the earlier successful Preview until a later Preview succeeds', async () => {
      const createObjectURL = vi.fn(() => 'blob:watermark-preview');
      const revokeObjectURL = vi.fn();
      vi.stubGlobal('URL', { createObjectURL, revokeObjectURL });
      let failPlan = false;
      vi.stubGlobal('fetch', vi.fn(async (url, init) => {
        if (failPlan && url === '/projects/1/assets/processing/watermark/plan') {
          return {
            ok: false,
            status: 400,
            json: async () => ({ ok: false, error: { code: 'WATERMARK_FILE_INVALID', message: 'The trusted Watermark file is invalid.' } }),
          };
        }
        return fetchState.fetchMock(url, init);
      }));
      const fixture = buildWatermarkRoot(doc);
      enhanceProcessingDialogs(doc);
      await openDialog(fixture);
      chooseCustomOutput(fixture);

      fixture.footer.previewBtn.dispatch('click');
      await flush();
      expect(fixture.footer.applyBtn.disabled).toBe(false);
      expect(fixture.previewImageWrap.hidden).toBe(false);

      failPlan = true;
      fixture.footer.previewBtn.dispatch('click');
      await flush();
      expect(fixture.footer.error.hidden).toBe(false);
      expect(fixture.footer.errorText.textContent).toBe('The trusted Watermark file is invalid.');
      expect(fixture.root.__ccPreviewValid).toBe(false);
      expect(fixture.footer.applyBtn.disabled).toBe(true);
      expect(fixture.footer.previewBtn.disabled).toBe(false);
      expect(revokeObjectURL).toHaveBeenCalledWith('blob:watermark-preview');
      expect(fixture.previewSection.hidden).toBe(true);
      expect(fixture.previewImageWrap.hidden).toBe(true);
      expect(fixture.previewImage.getAttribute('src')).toBeNull();
      expect(fixture.previewSource.textContent).toBe('');

      const applyCount = () => fetchState.calls.filter((c) => c.url === '/projects/1/assets/processing/watermark/apply').length;
      fixture.footer.applyBtn.dispatch('click');
      await flush();
      expect(applyCount()).toBe(0);

      failPlan = false;
      fixture.footer.previewBtn.dispatch('click');
      await flush();
      expect(fixture.footer.error.hidden).toBe(true);
      expect(fixture.footer.applyBtn.disabled).toBe(false);
      expect(fixture.previewImageWrap.hidden).toBe(false);
      expect(fixture.previewSource.textContent).toContain('Previewing source.png');
    });
  });

  describe('Global Watermarks manager', () => {
    it('decorates global Watermark options without changing the text-only native selection', () => {
      const fixture = buildWatermarkRoot(doc);
      addOption(fixture.watermarkSelect, '', 'Select a global Watermark…');
      addOption(fixture.watermarkSelect, '7', 'oliver.png — watermarks/oliver.png');
      const dropdown = makeNode('details', { 'data-cc-dropdown': '', 'data-cc-dropdown-mode': 'single' });
      const placeholder = makeNode('div');
      const placeholderLabel = makeNode('label');
      placeholderLabel.append(makeNode('input', { type: 'radio', value: '' }), makeNode('span'));
      placeholderLabel.children[1].textContent = 'Select a global Watermark…';
      placeholder.appendChild(placeholderLabel);
      const candidate = makeNode('div');
      const candidateLabel = makeNode('label');
      candidateLabel.append(makeNode('input', { type: 'radio', value: '7' }), makeNode('span'));
      candidateLabel.children[1].textContent = 'oliver.png — watermarks/oliver.png';
      candidate.appendChild(candidateLabel);
      dropdown.append(placeholder, candidate);
      fixture.root.appendChild(dropdown);
      fixture.root.__ccWatermarkCandidates = new Map([
        ['7', { id: 7, filename: 'oliver.png', relativePath: 'watermarks/oliver.png' }],
      ]);

      decorateWatermarkDropdownOptions(fixture.root);
      decorateWatermarkDropdownOptions(fixture.root);

      expect(placeholder.querySelector('img')).toBeNull();
      const image = candidate.querySelector('img');
      expect(image.getAttribute('src')).toBe('/processing/watermarks/7/image');
      expect(image.getAttribute('alt')).toBe('');
      expect(image.getAttribute('loading')).toBe('lazy');
      expect(candidate.querySelector('.processing-watermark-option-copy').textContent).toContain('oliver.png');
      expect(candidate.querySelectorAll('img')).toHaveLength(1);
      expect(fixture.watermarkSelect.options[1].textContent).toBe('oliver.png — watermarks/oliver.png');
    });

    it('loads global Watermark IDs into the processing selector', async () => {
      const processing = buildWatermarkRoot(doc);
      enhanceProcessingDialogs(doc);
      await openDialog(processing);

      expect(processing.watermarkSelect.options).toHaveLength(1);
      expect(processing.watermarkSelect.options[0].value).toBe('7');
      expect(processing.watermarkSelect.options[0].textContent).toContain('oliver.png');
      expect(processing.footer.previewBtn.disabled).toBe(true);
      processing.watermarkSelect.value = '7';
      processing.watermarkSelect.dispatch('change', { target: processing.watermarkSelect });
      expect(processing.footer.previewBtn.disabled).toBe(false);
    });

    it('uses the identical global candidate list for different project dialogs', async () => {
      const firstProject = buildWatermarkRoot(doc, '1');
      const secondProject = buildWatermarkRoot(doc, '8', 'processing-watermark-dialog-8');
      enhanceProcessingDialogs(doc);
      await openDialog(firstProject);
      await openDialog(secondProject);

      expect(firstProject.watermarkSelect.options.map((option) => [option.value, option.textContent]))
        .toEqual(secondProject.watermarkSelect.options.map((option) => [option.value, option.textContent]));
      expect(fetchState.calls.filter((call) => call.url === '/processing/watermarks' && call.method === 'GET')).toHaveLength(2);
      expect(fetchState.calls.some((call) => call.url.includes('/projects/1/watermarks'))).toBe(false);
      expect(fetchState.calls.some((call) => call.url.includes('/projects/8/watermarks'))).toBe(false);
    });

    it('loads global candidates, renders a safe thumbnail, and exposes no registry controls', async () => {
      const fixture = buildManageWatermarksRoot(doc);
      enhanceProcessingDialogs(doc);
      await openDialog(fixture);

      expect(fetchState.calls.some((call) => call.url === '/processing/watermarks' && call.method === 'GET')).toBe(true);
      expect(fixture.list.children).toHaveLength(1);
      const row = fixture.list.children[0];
      expect(row.dataset.watermarkId).toBe('7');
      expect(row.querySelector('img').src).toBe('/processing/watermarks/7/image');
      expect(row.querySelector('[data-processing-rename-watermark]')).toBeNull();
      expect(row.querySelector('[data-processing-replace-watermark]')).toBeNull();
      expect(row.querySelector('[data-processing-delete-watermark]')).toBeNull();
      expect(row.querySelector('input[type="file"]')).toBeNull();
    });

    it('renders the global-folder empty state when no candidates are indexed', async () => {
      fetchState.candidates.splice(0);
      const processing = buildWatermarkRoot(doc);
      const fixture = buildManageWatermarksRoot(doc);
      enhanceProcessingDialogs(doc);
      await openDialog(processing);
      await openDialog(fixture);

      expect(processing.watermarkSelect.options).toHaveLength(0);
      expect(processing.footer.previewBtn.disabled).toBe(true);
      expect(fixture.list.children).toHaveLength(1);
      expect(fixture.list.children[0].textContent).toContain('No Watermark PNGs found.');
    });

    it('scans the global Watermark folder, refreshes both views, preserves then clears selection', async () => {
      const processing = buildWatermarkRoot(doc);
      const manage = buildManageWatermarksRoot(doc);
      enhanceProcessingDialogs(doc);
      await openDialog(processing);
      processing.watermarkSelect.value = '7';
      processing.watermarkSelect.dispatch('change', { target: processing.watermarkSelect });
      processing.root.__ccPreviewValid = true;
      processing.footer.applyBtn.disabled = false;

      fetchState.candidates.push({ id: 8, filename: 'rory.png', relativePath: 'watermarks/rory.png' });
      await openDialog(manage);
      manage.scanButton.dispatch('click');
      await flush();

      expect(fetchState.calls.some((call) => call.url === '/processing/watermarks/scan' && call.method === 'POST')).toBe(true);
      expect(manage.list.children).toHaveLength(2);
      expect(processing.watermarkSelect.value).toBe('7');
      expect(processing.watermarkSelect.options.filter((option) => option.value === '7')).toHaveLength(1);
      expect(processing.watermarkSelect.options.some((option) => option.value === '8')).toBe(true);
      expect(manage.status.textContent).toContain('Scan complete');
      ['added', 'updated', 'restored', 'removed', 'total'].forEach((label) => expect(manage.status.textContent).toContain(label));
      expect(processing.footer.applyBtn.disabled).toBe(false);

      fetchState.candidates.splice(0);
      manage.scanButton.dispatch('click');
      await flush();
      expect(processing.watermarkSelect.value).toBe('');
      expect(processing.root.__ccPreviewValid).toBe(false);
      expect(processing.footer.applyBtn.disabled).toBe(true);
      expect(manage.list.children[0].textContent).toContain('No Watermark PNGs found.');
    });

    it('keeps global Scan available independently of project state', async () => {
      const fixture = buildManageWatermarksRoot(doc);
      enhanceProcessingDialogs(doc);
      await openDialog(fixture);

      expect(fixture.list.children).toHaveLength(1);
      expect(fixture.scanButton.disabled).toBe(false);
      fixture.scanButton.dispatch('click');
      await flush();
      expect(fetchState.calls.some((call) => call.url === '/processing/watermarks/scan')).toBe(true);
    });
  });

  describe('Shared number steppers', () => {
    it('enhances number fields once, uses native steps, and mirrors their accessible and disabled state', () => {
      const root = makeNode('div');
      const field = makeNode('div', { class: 'field' });
      const label = makeNode('label', { for: 'watermark-opacity' });
      label.textContent = 'Opacity';
      const input = makeNode('input', {
        id: 'watermark-opacity', type: 'number', min: '0', max: '100', step: '0.5', value: '99.5',
      });
      const inputEvents = vi.fn();
      const changeEvents = vi.fn();
      input.addEventListener('input', inputEvents);
      input.addEventListener('change', changeEvents);
      input.stepUp = vi.fn(() => {
        if (input.value !== '100') input.value = '100';
      });
      input.stepDown = vi.fn(() => {
        if (input.value !== '0') input.value = '99.5';
      });
      field.append(label, input);
      root.appendChild(field);
      doc.appendChild(root);

      expect(enhanceNumberInputs(doc)).toBe(1);
      expect(enhanceNumberInputs(doc)).toBe(0);
      const wrapper = input.parentNode;
      const [decrement, increment] = wrapper.children.slice(1);
      expect(root.querySelectorAll('[data-number-stepper]')).toHaveLength(1);
      expect([decrement.textContent, increment.textContent]).toEqual(['−', '+']);
      expect(decrement.getAttribute('aria-label')).toBe('Decrease Opacity');
      expect(increment.getAttribute('aria-label')).toBe('Increase Opacity');

      increment.dispatch('click');
      increment.dispatch('click');
      decrement.dispatch('click');
      expect(input.value).toBe('99.5');
      expect(input.stepUp).toHaveBeenCalledTimes(2);
      expect(input.stepDown).toHaveBeenCalledTimes(1);
      expect(inputEvents).toHaveBeenCalledTimes(2);
      expect(changeEvents).toHaveBeenCalledTimes(2);

      input.disabled = true;
      enhanceNumberInputs(doc);
      expect(decrement.disabled).toBe(true);
      expect(increment.disabled).toBe(true);
      input.disabled = false;
      enhanceNumberInputs(doc);
      expect(decrement.disabled).toBe(false);

      input.readOnly = true;
      increment.dispatch('click');
      expect(input.stepUp).toHaveBeenCalledTimes(2);

      const dynamic = makeNode('input', { type: 'number', value: '1', step: '1' });
      dynamic.stepUp = vi.fn(() => { dynamic.value = '2'; });
      root.appendChild(dynamic);
      expect(enhanceNumberInputs(root)).toBe(1);
      expect(dynamic.parentNode.querySelectorAll('[data-number-stepper-direction]')).toHaveLength(2);
    });

    it('initializes representative asset surfaces without an observer, avoids repeated DOM writes, and enhances replacement roots', () => {
      const observer = vi.fn(() => {
        throw new Error('The number-stepper enhancement must not install a document observer.');
      });
      doc.defaultView.MutationObserver = observer;

      const projects = makeNode('main', { 'data-projects-live-region': '' });
      const projectAssets = makeNode('main', { 'data-project-assets-live-region': '' });
      const assetViewer = makeNode('main', { 'data-asset-library-live-region': '' });
      const makeNumberField = (labelText) => {
        const field = makeNode('div', { class: 'field' });
        const label = makeNode('label');
        label.textContent = labelText;
        const input = makeNode('input', { type: 'number', value: '1', step: '1' });
        field.append(label, input);
        return { field, input };
      };
      const projectField = makeNumberField('Projects per page');
      const assetField = makeNumberField('Asset size');
      const viewerField = makeNumberField('Viewer zoom');
      projects.appendChild(projectField.field);
      projectAssets.appendChild(assetField.field);
      assetViewer.appendChild(viewerField.field);
      doc.append(projects, projectAssets, assetViewer);

      expect(() => enhanceNumberInputs(doc)).not.toThrow();
      expect(observer).not.toHaveBeenCalled();
      expect(doc.querySelectorAll('[data-number-stepper]')).toHaveLength(3);

      const enhancedNodes = doc.querySelectorAll('[data-number-stepper], [data-number-stepper-direction]');
      let writes = 0;
      enhancedNodes.forEach((node) => {
        const setAttribute = node.setAttribute.bind(node);
        node.setAttribute = (...args) => {
          writes += 1;
          return setAttribute(...args);
        };
      });
      expect(enhanceNumberInputs(doc)).toBe(0);
      expect(enhanceNumberInputs(doc)).toBe(0);
      expect(writes).toBe(0);

      const replacement = makeNode('main', { 'data-project-assets-live-region': '' });
      const replacementField = makeNumberField('Replacement asset size');
      replacement.appendChild(replacementField.field);
      projectAssets.children.slice().forEach((child) => child.remove());
      projectAssets.appendChild(replacement);
      expect(enhanceNumberInputs(replacement)).toBe(1);
      expect(enhanceNumberInputs(replacement)).toBe(0);
      expect(replacement.querySelectorAll('[data-number-stepper]')).toHaveLength(1);
      expect(replacement.querySelectorAll('[data-number-stepper-direction]')).toHaveLength(2);
    });

    it('enhances dynamically inserted scale-map number fields through Processing lifecycle', () => {
      const scaleMap = buildManageScaleMapRoot(doc);
      enhanceProcessingDialogs(doc);

      scaleMap.addRow.dispatch('click');

      expect(scaleMap.rows.querySelectorAll('input[type="number"]')).toHaveLength(3);
      expect(scaleMap.rows.querySelectorAll('[data-number-stepper]')).toHaveLength(3);
      expect(scaleMap.rows.querySelectorAll('[data-number-stepper-direction]')).toHaveLength(6);
    });

    it('routes a real Watermark numeric change through Processing dirty tracking', async () => {
      const fixture = buildWatermarkRoot(doc);
      const field = makeNode('div', { class: 'field' });
      const label = makeNode('label', { for: 'watermark-opacity' });
      label.textContent = 'Opacity';
      const opacity = makeNode('input', {
        id: 'watermark-opacity', type: 'number', value: '75', step: '5',
        'data-processing-field': 'opacity', 'data-processing-type': 'float',
      });
      opacity.stepUp = vi.fn(() => { opacity.value = '80'; });
      field.append(label, opacity);
      fixture.root.appendChild(field);

      enhanceProcessingDialogs(doc);
      await openDialog(fixture);
      fixture.root.__ccPreviewValid = true;
      fixture.footer.applyBtn.disabled = false;
      fixture.footer.previewBtn.disabled = false;
      enhanceNumberInputs(doc);

      opacity.parentNode.querySelector('[data-number-stepper-direction="increment"]').dispatch('click');

      expect(opacity.value).toBe('80');
      expect(opacity.stepUp).toHaveBeenCalledTimes(1);
      expect(fixture.root.__ccPreviewValid).toBe(false);
      expect(fixture.footer.applyBtn.disabled).toBe(true);
      expect(fixture.footer.previewBtn.disabled).toBe(false);
    });
  });
});

// ─── Consecutive Workflow Prompt runs from one still-open dialog ─────────

describe('consecutive Workflow Prompt runs in one open dialog', () => {
  const PLAN_PATH = '/projects/1/assets/processing/workflow-prompt/plan';
  const APPLY_PATH = '/projects/1/assets/processing/workflow-prompt/apply';
  const PRESET_A = {
    id: 11, operationType: 'workflow-prompt', displayName: 'Workflow A', watermarkId: null,
    config: { positive: [{ type: 'append', text: ', run a' }], negative: [{ type: 'remove', text: 'blurry' }] },
  };
  const PRESET_B = {
    id: 12, operationType: 'workflow-prompt', displayName: 'Workflow B', watermarkId: null,
    config: { positive: [{ type: 'replace', search: 'sunset', replacement: 'sunrise' }], negative: [{ type: 'prepend', text: 'lowres, ' }] },
  };

  let doc;
  let fetchState;
  let applyJobIds;
  let jobResponses;
  let planOverrides;
  let applyOverrides;

  const ok = (body, status = 200) => ({ ok: true, status, json: async () => body });
  const jobPayload = (id, state, { progress = null, result = null, error = null, summary } = {}) => ({
    ok: true, job: { id, state, progress, result, error, ...(summary ? { report: { state: 'published', summary, detail: 'available' } } : {}) },
  });
  const succeeded = (id, changedCount) => jobPayload(id, 'succeeded', {
    summary: reportSummary('workflow_prompt_edit', { replaced: changedCount }),
  });

  beforeEach(() => {
    vi.useFakeTimers();
    doc = makeDocument();
    fetchState = makeFetchMock();
    fetchState.seed(PRESET_A);
    fetchState.seed(PRESET_B);
    applyJobIds = [];
    jobResponses = new Map();
    planOverrides = [];
    applyOverrides = [];
    const delegate = fetchState.fetchMock;
    const fetchMock = vi.fn(async (url, init = {}) => {
      const method = init.method || 'POST';
      if (url === PLAN_PATH || url === APPLY_PATH) {
        fetchState.calls.push({ url, method, body: JSON.parse(init.body) });
        if (url === PLAN_PATH) {
          if (planOverrides.length) return planOverrides.shift();
          return ok({
            ok: true,
            operation: 'workflow-prompt',
            plan: { counts: { total: 1, eligible: 1, changed: 1 }, items: [{ assetId: 5, relativePath: 'final/a.png', status: 'ready' }] },
          });
        }
        if (applyOverrides.length) return applyOverrides.shift();
        const jobId = applyJobIds.shift();
        if (!jobId) throw new Error('Unexpected Workflow Prompt apply.');
        return ok({ ok: true, operation: 'workflow-prompt', jobId }, 202);
      }
      const jobMatch = url.match(/^\/processing\/jobs\/([^/]+)$/);
      if (jobMatch && method === 'GET') {
        fetchState.calls.push({ url, method });
        const queue = jobResponses.get(jobMatch[1]);
        if (!queue?.length) throw new Error(`Unexpected poll for ${jobMatch[1]}.`);
        return ok(queue.length > 1 ? queue.shift() : queue[0]);
      }
      return delegate(url, init);
    });
    vi.stubGlobal('document', doc);
    vi.stubGlobal('fetch', fetchMock);
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  function buildFixture() {
    const fixture = buildWorkflowRoot(doc);
    // The real Workflow dialog renders scopeSection('workflow'); the shared
    // preset fixture omits it, so add the project scope radio Preview needs.
    const scope = makeNode('fieldset', { 'data-processing-scope': '' });
    scope.appendChild(makeNode('input', { type: 'radio', value: 'project', 'data-processing-scope-option': 'project' }));
    fixture.root.insertBefore(scope, fixture.footer.error);
    fixture.resultBody = makeNode('div', { 'data-processing-result-body': '' });
    fixture.footer.result.appendChild(fixture.resultBody);
    fixture.closeEvents = 0;
    fixture.dialog.addEventListener('close', () => { fixture.closeEvents += 1; });
    return fixture;
  }

  async function settle() {
    await flush();
    await vi.advanceTimersByTimeAsync(0);
    await flush();
  }

  async function openOnce(fixture) {
    enhanceProcessingDialogs(doc);
    doc.dispatch('click', { target: fixture.trigger });
    await settle();
  }

  async function selectPreset(fixture, id) {
    fixture.preset.select.value = String(id);
    fixture.preset.select.dispatch('change', { target: fixture.preset.select });
    await settle();
  }

  async function click(button) {
    button.dispatch('click', { target: button });
    await settle();
  }

  const requestsTo = (url) => fetchState.calls.filter((call) => call.url === url);
  const pollsFor = (jobId) => requestsTo(`/processing/jobs/${jobId}`).length;
  const ruleValues = (fixture, side) => fixture.sides[side].list.children.map((row) => {
    const type = row.querySelector('[data-processing-rule-operation]').value;
    return type === 'replace'
      ? { type, search: row.querySelector('[data-processing-rule-search]').value, replacement: row.querySelector('[data-processing-rule-replacement]').value }
      : { type, text: row.querySelector('[data-processing-rule-text]').value };
  });

  function expectIdleAndReady(fixture) {
    expect(fixture.root.__ccProcessingJob ?? null).toBeNull();
    expect(fixture.root.__ccProcessingBusy).toBe(false);
    expect(fixture.root.__ccProcessingSubmission).toBeNull();
    expect(fixture.root.__ccProcessingJobPolling ?? null).toBeNull();
    expect(fixture.root.__ccProcessingJobPollTimer ?? null).toBeNull();
    expect(vi.getTimerCount()).toBe(0);
    expect(fixture.footer.previewBtn.disabled).toBe(false);
  }

  it('consecutive Workflow Prompt success → success tracks a fresh job built from the current preset', async () => {
    const fixture = buildFixture();
    applyJobIds.push('job-a', 'job-b');
    jobResponses.set('job-a', [jobPayload('job-a', 'queued'), succeeded('job-a', 1)]);
    jobResponses.set('job-b', [
      jobPayload('job-b', 'running', { progress: { completed: 0, total: 1 } }),
      succeeded('job-b', 2),
    ]);
    await openOnce(fixture);

    // Run A from preset A.
    await selectPreset(fixture, PRESET_A.id);
    expect(ruleValues(fixture, 'positive')).toEqual(PRESET_A.config.positive);
    await click(fixture.footer.previewBtn);
    expect(fixture.footer.applyBtn.disabled).toBe(false);
    await click(fixture.footer.applyBtn);
    expect(fixture.root.__ccProcessingJob).toMatchObject({ id: 'job-a' });
    expect(fixture.footer.status.textContent).toBe('Processing queued.');
    expect(fixture.footer.previewBtn.disabled).toBe(true);
    expect(fixture.footer.applyBtn.disabled).toBe(true);
    await vi.advanceTimersByTimeAsync(1_000);
    await settle();

    // A reached terminal success: the dialog is still open and ready again.
    expect(fixture.footer.status.textContent).toBe('Applied.');
    expect(fixture.resultBody.children.filter((p) => p.tagName === 'P').map((p) => p.textContent)).toEqual(['Changed: 1']);
    expectIdleAndReady(fixture);
    expect(fixture.root.__ccPreviewValid).toBe(false);
    expect(fixture.footer.applyBtn.disabled).toBe(true);
    const jobAPolls = pollsFor('job-a');
    expect(jobAPolls).toBe(2);
    await vi.advanceTimersByTimeAsync(5_000);
    expect(pollsFor('job-a')).toBe(jobAPolls);

    // Run B from preset B in the same dialog instance.
    await selectPreset(fixture, PRESET_B.id);
    expect(ruleValues(fixture, 'positive')).toEqual(PRESET_B.config.positive);
    expect(ruleValues(fixture, 'negative')).toEqual(PRESET_B.config.negative);
    expect(fixture.footer.result.hidden).toBe(true);
    await click(fixture.footer.previewBtn);
    await click(fixture.footer.applyBtn);
    expect(fixture.root.__ccProcessingJob).toMatchObject({ id: 'job-b' });
    expect(fixture.footer.status.textContent).toBe('Processing… 0 of 1.');
    await vi.advanceTimersByTimeAsync(1_000);
    await settle();

    expect(fixture.footer.status.textContent).toBe('Applied.');
    expect(fixture.resultBody.children.filter((p) => p.tagName === 'P').map((p) => p.textContent)).toEqual(['Changed: 2']);
    expectIdleAndReady(fixture);
    expect(pollsFor('job-a')).toBe(jobAPolls);
    expect(pollsFor('job-b')).toBe(2);

    const plans = requestsTo(PLAN_PATH).map((call) => call.body);
    const applies = requestsTo(APPLY_PATH).map((call) => call.body);
    expect(plans).toEqual([
      { scope: { type: 'project' }, presetId: PRESET_A.id },
      { scope: { type: 'project' }, presetId: PRESET_B.id },
    ]);
    expect(applies).toEqual(plans);
    expect(fixture.closeEvents).toBe(0);
  });

  it('consecutive Workflow Prompt runs require a fresh Preview after success even with unchanged inputs', async () => {
    const fixture = buildFixture();
    applyJobIds.push('job-a', 'job-b');
    jobResponses.set('job-a', [succeeded('job-a', 1)]);
    jobResponses.set('job-b', [succeeded('job-b', 1)]);
    await openOnce(fixture);

    await selectPreset(fixture, PRESET_A.id);
    await click(fixture.footer.previewBtn);
    await click(fixture.footer.applyBtn);
    expectIdleAndReady(fixture);

    // A's Preview is retired: Apply cannot resubmit it without a new Preview.
    await click(fixture.footer.applyBtn);
    expect(requestsTo(APPLY_PATH)).toHaveLength(1);
    expect(requestsTo(PLAN_PATH)).toHaveLength(1);

    await click(fixture.footer.previewBtn);
    expect(requestsTo(PLAN_PATH)).toHaveLength(2);
    expect(fixture.footer.applyBtn.disabled).toBe(false);
    await click(fixture.footer.applyBtn);
    expect(requestsTo(APPLY_PATH)).toHaveLength(2);
    expect(pollsFor('job-a')).toBe(1);
    expect(pollsFor('job-b')).toBe(1);
    expectIdleAndReady(fixture);
    expect(fixture.closeEvents).toBe(0);
  });

  it('consecutive Workflow Prompt success → failure → custom run clears failed job state and serializes current rules', async () => {
    const fixture = buildFixture();
    applyJobIds.push('job-a', 'job-b', 'job-c');
    jobResponses.set('job-a', [succeeded('job-a', 1)]);
    jobResponses.set('job-b', [
      jobPayload('job-b', 'running', { progress: { completed: 0, total: 1 } }),
      jobPayload('job-b', 'failed', { error: { code: 'PROCESSING_FAILED', message: 'Processing failed.' } }),
    ]);
    jobResponses.set('job-c', [succeeded('job-c', 3)]);
    await openOnce(fixture);

    await selectPreset(fixture, PRESET_A.id);
    await click(fixture.footer.previewBtn);
    await click(fixture.footer.applyBtn);
    expect(fixture.footer.status.textContent).toBe('Applied.');
    expectIdleAndReady(fixture);

    await selectPreset(fixture, PRESET_B.id);
    await click(fixture.footer.previewBtn);
    await click(fixture.footer.applyBtn);
    expect(fixture.root.__ccProcessingJob).toMatchObject({ id: 'job-b' });
    await vi.advanceTimersByTimeAsync(1_000);
    await settle();

    // B failed: busy/polling/job ownership are released and the error is shown.
    expect(fixture.footer.error.hidden).toBe(false);
    expect(fixture.footer.errorText.textContent).toBe('Processing failed.');
    expect(fixture.footer.status.textContent).toBe('');
    expectIdleAndReady(fixture);
    expect(pollsFor('job-b')).toBe(2);
    // Observed contract: a failed job does not invalidate B's Preview, so
    // Apply is re-enabled for the same, unchanged inputs.
    expect(fixture.root.__ccPreviewValid).toBe(true);
    expect(fixture.footer.applyBtn.disabled).toBe(false);

    // Edit the rules loaded from preset B: the next request is rebuilt from
    // the live rows as custom options, not from B's preset request.
    const firstPositive = fixture.sides.positive.list.children[0];
    const search = firstPositive.querySelector('[data-processing-rule-search]');
    search.value = 'dusk';
    search.dispatch('input', { target: search });
    expect(fixture.preset.modified.hidden).toBe(false);
    expect(fixture.root.__ccPreviewValid).toBe(false);
    expect(fixture.footer.applyBtn.disabled).toBe(true);

    await click(fixture.footer.previewBtn);
    expect(fixture.footer.error.hidden).toBe(true);
    await click(fixture.footer.applyBtn);
    expect(fixture.footer.status.textContent).toBe('Applied.');
    expect(fixture.resultBody.children.filter((p) => p.tagName === 'P').map((p) => p.textContent)).toEqual(['Changed: 3']);
    expect(fixture.footer.error.hidden).toBe(true);
    expectIdleAndReady(fixture);

    const expectedCustom = {
      scope: { type: 'project' },
      options: {
        positive: { rules: [{ type: 'replace', search: 'dusk', replacement: 'sunrise' }] },
        negative: { rules: [{ type: 'prepend', text: 'lowres, ' }] },
      },
    };
    const plans = requestsTo(PLAN_PATH).map((call) => call.body);
    expect(plans).toEqual([
      { scope: { type: 'project' }, presetId: PRESET_A.id },
      { scope: { type: 'project' }, presetId: PRESET_B.id },
      expectedCustom,
    ]);
    expect(requestsTo(APPLY_PATH).map((call) => call.body)).toEqual(plans);
    expect(pollsFor('job-a')).toBe(1);
    expect(pollsFor('job-b')).toBe(2);
    expect(pollsFor('job-c')).toBe(1);
    expect(fixture.closeEvents).toBe(0);
  });

  it('consecutive Workflow Prompt safe failure → immediate retry with unchanged inputs submits a fresh job', async () => {
    const fixture = buildFixture();
    applyJobIds.push('job-a', 'job-b');
    jobResponses.set('job-a', [jobPayload('job-a', 'failed', { error: { code: 'PROCESSING_FAILED', message: 'Processing failed.' } })]);
    jobResponses.set('job-b', [succeeded('job-b', 1)]);
    await openOnce(fixture);

    await selectPreset(fixture, PRESET_A.id);
    await click(fixture.footer.previewBtn);
    await click(fixture.footer.applyBtn);
    expect(fixture.footer.errorText.textContent).toBe('Processing failed.');
    expectIdleAndReady(fixture);
    expect(fixture.root.__ccPreviewValid).toBe(true);
    expect(fixture.footer.applyBtn.disabled).toBe(false);

    await click(fixture.footer.applyBtn);
    expect(fixture.footer.status.textContent).toBe('Applied.');
    expectIdleAndReady(fixture);
    expect(requestsTo(PLAN_PATH)).toHaveLength(1);
    expect(requestsTo(APPLY_PATH).map((call) => call.body)).toEqual([
      { scope: { type: 'project' }, presetId: PRESET_A.id },
      { scope: { type: 'project' }, presetId: PRESET_A.id },
    ]);
    expect(pollsFor('job-a')).toBe(1);
    expect(pollsFor('job-b')).toBe(1);
    expect(fixture.closeEvents).toBe(0);
  });

  it('Workflow Prompt shows where to look when its job is refused for pending recovery, and can be applied again', async () => {
    const fixture = buildFixture();
    const message = 'One or more affected files have pending recovery, so nothing was changed. Check Recovery Details for this project first, then try again.';
    applyJobIds.push('job-a', 'job-b');
    jobResponses.set('job-a', [jobPayload('job-a', 'failed', { error: { code: 'NATIVE_PATH_PENDING', message } })]);
    jobResponses.set('job-b', [succeeded('job-b', 1)]);
    await openOnce(fixture);
    await selectPreset(fixture, PRESET_A.id);
    await click(fixture.footer.previewBtn);
    await click(fixture.footer.applyBtn);
    await vi.advanceTimersByTimeAsync(1_000);
    await settle();
    expectIdleAndReady(fixture);
    expect(fixture.footer.error.hidden).toBe(false);
    expect(fixture.footer.errorText.textContent).toBe(message);
    expect(fixture.footer.status.textContent).toBe('');

    await click(fixture.footer.applyBtn);
    await vi.advanceTimersByTimeAsync(1_000);
    await settle();
    expect(fixture.footer.status.textContent).toBe('Applied.');
    expect(fixture.footer.error.hidden).toBe(true);
  });

  it('consecutive Workflow Prompt recovery required failure keeps Apply blocked until a manual scan and a fresh Preview', async () => {
    const fixture = buildFixture();
    const recoveryStatus = 'Recovery required. Review Recovery Details, then run Preview again before applying.';
    const recoveryMessage = 'Recovery required. CreatorCrate could not confirm the state of this project\'s files. Review Recovery Details, then run Preview again before applying.';
    const gatedPlan = () => ({
      ok: false, status: 409, json: async () => ({ ok: false, error: { code: 'PROCESSING_RECOVERY_REQUIRED', message: recoveryMessage } }),
    });
    applyJobIds.push('job-a', 'job-b');
    jobResponses.set('job-a', [
      jobPayload('job-a', 'running', { progress: { completed: 0, total: 1 } }),
      jobPayload('job-a', 'failed', { error: { code: 'PROCESSING_RECOVERY_REQUIRED', message: recoveryMessage } }),
    ]);
    jobResponses.set('job-b', [succeeded('job-b', 1)]);
    await openOnce(fixture);

    await selectPreset(fixture, PRESET_A.id);
    await click(fixture.footer.previewBtn);
    await click(fixture.footer.applyBtn);
    await vi.advanceTimersByTimeAsync(1_000);
    await settle();

    // Lifecycle recovers normally; the guidance names the manual scan.
    expectIdleAndReady(fixture);
    expect(pollsFor('job-a')).toBe(2);
    expect(fixture.footer.error.hidden).toBe(false);
    expect(fixture.footer.errorText.textContent).toBe(recoveryMessage);
    expect(fixture.footer.status.textContent).toBe(recoveryStatus);
    expect(fixture.footer.status.textContent).toMatch(/Review Recovery Details/);

    // The old Preview is retired: Apply cannot resubmit it.
    expect(fixture.root.__ccPreviewValid).toBe(false);
    expect(fixture.footer.applyBtn.disabled).toBe(true);
    await click(fixture.footer.applyBtn);
    await vi.advanceTimersByTimeAsync(5_000);
    expect(requestsTo(APPLY_PATH)).toHaveLength(1);
    expect(fetchState.calls.some((call) => /scan/.test(call.url))).toBe(false);

    // Before the manual scan the server refuses Preview, so Apply stays locked.
    planOverrides.push(gatedPlan());
    await click(fixture.footer.previewBtn);
    expect(fixture.root.__ccPreviewValid).toBe(false);
    expect(fixture.footer.applyBtn.disabled).toBe(true);
    expect(fixture.footer.errorText.textContent).toBe(recoveryMessage);
    expect(fixture.footer.status.textContent).toBe(recoveryStatus);

    // Closing and reopening the dialog restores nothing while the gate holds.
    fixture.dialog.dispatch('close');
    doc.dispatch('click', { target: fixture.trigger });
    await settle();
    expect(fixture.footer.applyBtn.disabled).toBe(true);
    planOverrides.push(gatedPlan());
    await click(fixture.footer.previewBtn);
    expect(fixture.root.__ccPreviewValid).toBe(false);
    expect(fixture.footer.applyBtn.disabled).toBe(true);
    expect(requestsTo(APPLY_PATH)).toHaveLength(1);

    // After the manual scan clears the server gate, a fresh Preview is the
    // only way back to Apply.
    await selectPreset(fixture, PRESET_A.id);
    expect(fixture.footer.applyBtn.disabled).toBe(true);
    await click(fixture.footer.previewBtn);
    expect(fixture.footer.applyBtn.disabled).toBe(false);
    await click(fixture.footer.applyBtn);
    expect(fixture.footer.status.textContent).toBe('Applied.');
    expectIdleAndReady(fixture);
    expect(requestsTo(PLAN_PATH)).toHaveLength(4);
    expect(requestsTo(APPLY_PATH)).toHaveLength(2);
    expect(pollsFor('job-b')).toBe(1);
    expect(fetchState.calls.some((call) => /scan/.test(call.url))).toBe(false);
  });
  it('consecutive Workflow Prompt ordinary direct Apply rejection keeps the Preview retryable', async () => {
    const fixture = buildFixture();
    applyOverrides.push({
      ok: false, status: 500, json: async () => ({ ok: false, error: { code: 'PROCESSING_FAILED', message: 'Processing failed.' } }),
    });
    applyJobIds.push('job-a');
    jobResponses.set('job-a', [succeeded('job-a', 1)]);
    await openOnce(fixture);

    await selectPreset(fixture, PRESET_A.id);
    await click(fixture.footer.previewBtn);
    await click(fixture.footer.applyBtn);
    expect(fixture.footer.errorText.textContent).toBe('Processing failed.');
    expect(fixture.footer.status.textContent).toBe('');
    expectIdleAndReady(fixture);
    expect(fixture.root.__ccPreviewValid).toBe(true);
    expect(fixture.footer.applyBtn.disabled).toBe(false);

    await click(fixture.footer.applyBtn);
    expect(fixture.footer.status.textContent).toBe('Applied.');
    expect(requestsTo(PLAN_PATH)).toHaveLength(1);
    expect(requestsTo(APPLY_PATH)).toHaveLength(2);
    expect(fixture.closeEvents).toBe(0);
  });

  it('consecutive Workflow Prompt direct Apply recovery required rejection blocks Apply until a manual scan and a fresh Preview', async () => {
    const fixture = buildFixture();
    const recoveryStatus = 'Recovery required. Review Recovery Details, then run Preview again before applying.';
    const recoveryMessage = 'Recovery required. CreatorCrate could not confirm the state of this project\'s files. Review Recovery Details, then run Preview again before applying.';
    // Another dialog gated the project after this dialog's Preview succeeded.
    applyOverrides.push({
      ok: false, status: 409, json: async () => ({ ok: false, error: { code: 'PROCESSING_RECOVERY_REQUIRED', message: recoveryMessage } }),
    });
    applyJobIds.push('job-b');
    jobResponses.set('job-b', [succeeded('job-b', 1)]);
    await openOnce(fixture);

    await selectPreset(fixture, PRESET_A.id);
    await click(fixture.footer.previewBtn);
    expect(fixture.root.__ccPreviewValid).toBe(true);
    expect(fixture.footer.applyBtn.disabled).toBe(false);
    await click(fixture.footer.applyBtn);

    // Busy clears normally, but the Preview is retired and Apply stays locked.
    expectIdleAndReady(fixture);
    expect(fixture.root.__ccPreviewValid).toBe(false);
    expect(fixture.footer.applyBtn.disabled).toBe(true);
    expect(fixture.footer.error.hidden).toBe(false);
    expect(fixture.footer.errorText.textContent).toBe(recoveryMessage);
    expect(fixture.footer.status.textContent).toBe(recoveryStatus);
    expect(fetchState.calls.some((call) => /^\/processing\/jobs\//.test(call.url))).toBe(false);

    await click(fixture.footer.applyBtn);
    await vi.advanceTimersByTimeAsync(5_000);
    expect(requestsTo(APPLY_PATH)).toHaveLength(1);
    expect(fetchState.calls.some((call) => /scan/.test(call.url))).toBe(false);
    expect(fixture.closeEvents).toBe(0);

    // After the manual scan clears the server gate, a fresh Preview restores Apply.
    await click(fixture.footer.previewBtn);
    expect(fixture.footer.applyBtn.disabled).toBe(false);
    await click(fixture.footer.applyBtn);
    expect(fixture.footer.status.textContent).toBe('Applied.');
    expectIdleAndReady(fixture);
    expect(requestsTo(PLAN_PATH)).toHaveLength(2);
    expect(requestsTo(APPLY_PATH)).toHaveLength(2);
    expect(pollsFor('job-b')).toBe(1);
    expect(fixture.closeEvents).toBe(0);
  });
});

// ─── Workflow rule enable/disable toggle (Image Workflow Editor M2 WP4) ───

describe('Workflow rule enable/disable toggle', () => {
  const PLAN_PATH = '/projects/1/assets/processing/workflow-prompt/plan';
  const APPLY_PATH = '/projects/1/assets/processing/workflow-prompt/apply';
  let doc;
  let fetchState;
  let pendingPlans;

  const ok = (body, status = 200) => ({ ok: true, status, json: async () => body });
  const planResponse = () => ok({
    ok: true,
    operation: 'workflow-prompt',
    plan: { counts: { total: 1, eligible: 1, changed: 1 }, items: [{ assetId: 5, relativePath: 'final/a.png', status: 'ready' }] },
  });

  beforeEach(() => {
    doc = makeDocument();
    fetchState = makeFetchMock();
    pendingPlans = null;
    const delegate = fetchState.fetchMock;
    const fetchMock = vi.fn(async (url, init = {}) => {
      if (url === PLAN_PATH || url === APPLY_PATH) {
        fetchState.calls.push({ url, method: init.method || 'POST', body: JSON.parse(init.body) });
        if (url === PLAN_PATH) {
          if (pendingPlans) return new Promise((resolve) => pendingPlans.push(() => resolve(planResponse())));
          return planResponse();
        }
        return ok({ ok: true, operation: 'workflow-prompt', result: { changedCount: 1, unchangedCount: 0 } });
      }
      return delegate(url, init);
    });
    fetchState.fetchMock = fetchMock;
    vi.stubGlobal('document', doc);
    vi.stubGlobal('fetch', fetchMock);
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  async function open(seed = [], prepare = () => {}) {
    seed.forEach((preset) => fetchState.seed(structuredClone(preset)));
    const fixture = buildWorkflowRoot(doc);
    prepare(fixture);
    const scope = makeNode('fieldset', { 'data-processing-scope': '' });
    scope.appendChild(makeNode('input', { type: 'radio', value: 'project', 'data-processing-scope-option': 'project' }));
    fixture.root.insertBefore(scope, fixture.footer.error);
    const resultBody = makeNode('div', { 'data-processing-result-body': '' });
    fixture.footer.result.appendChild(resultBody);
    enhanceProcessingDialogs(doc);
    doc.dispatch('click', { target: fixture.trigger });
    await flush();
    return fixture;
  }

  async function selectPreset(fixture, id) {
    fixture.preset.select.value = String(id);
    fixture.preset.select.dispatch('change', { target: fixture.preset.select });
    await flush();
  }

  const rows = (fixture, side) => fixture.sides[side].list.children;
  const toggleOf = (row) => row.querySelector('[data-processing-toggle-rule]');
  const click = async (button) => { button.dispatch('click', { target: button }); await flush(); };
  const lastCall = (url) => fetchState.calls.filter((call) => call.url === url).at(-1);

  const PRESET = {
    id: 21, operationType: 'workflow-prompt', displayName: 'Mixed', watermarkId: null,
    config: {
      positive: [
        { type: 'remove', text: 'masterwork, ' },
        { type: 'replace', search: 'cat', replacement: 'dog', enabled: false },
      ],
      negative: [{ type: 'append', text: ', lowres' }],
    },
  };

  it('renders legacy rules enabled, enabled:false rules disabled, with the toggle immediately left of X', async () => {
    const fixture = await open([PRESET]);
    await selectPreset(fixture, PRESET.id);

    const [legacy, disabled] = rows(fixture, 'positive');
    for (const row of [legacy, disabled]) {
      const actions = toggleOf(row).parentNode;
      const remove = row.querySelector('[data-processing-remove-rule]');
      expect(remove.parentNode).toBe(actions);
      expect(actions.children.indexOf(toggleOf(row)) + 1).toBe(actions.children.indexOf(remove));
      expect(actions.children).toHaveLength(2);
    }
    expect(legacy.hasAttribute('data-processing-rule-disabled')).toBe(false);
    expect(toggleOf(legacy).getAttribute('aria-pressed')).toBe('true');
    expect(toggleOf(legacy).getAttribute('aria-label')).toBe('Disable rule');
    expect(toggleOf(legacy).getAttribute('title')).toBe('Disable rule');
    expect(disabled.hasAttribute('data-processing-rule-disabled')).toBe(true);
    expect(toggleOf(disabled).getAttribute('aria-pressed')).toBe('false');
    expect(toggleOf(disabled).getAttribute('aria-label')).toBe('Enable rule');
    expect(toggleOf(disabled).getAttribute('title')).toBe('Enable rule');
    expect(disabled.querySelector('[data-processing-rule-search]').value).toBe('cat');
    expect(disabled.querySelector('[data-processing-rule-replacement]').value).toBe('dog');
    expect(disabled.querySelector('[data-cc-dropdown-summary-current]').textContent).toBe('Replace');
    // Fresh rows (Add rule) start enabled.
    fixture.sides.negative.addButton.dispatch('click');
    expect(toggleOf(rows(fixture, 'negative').at(-1)).getAttribute('aria-pressed')).toBe('true');
  });

  it('toggles in place, marks the draft modified, invalidates Preview, and restores the same configuration', async () => {
    const fixture = await open([PRESET]);
    await selectPreset(fixture, PRESET.id);
    await click(fixture.footer.previewBtn);
    expect(fixture.footer.applyBtn.disabled).toBe(false);
    expect(fixture.preset.modified.hidden).toBe(true);

    const before = rows(fixture, 'positive').slice();
    const legacy = before[0];
    const operation = legacy.querySelector('[data-processing-rule-operation]');
    const dropdown = legacy.querySelector('[data-cc-dropdown]');

    await click(toggleOf(legacy));
    expect(toggleOf(legacy).getAttribute('aria-pressed')).toBe('false');
    expect(toggleOf(legacy).getAttribute('aria-label')).toBe('Enable rule');
    expect(fixture.root.__ccDirty).toBe(true);
    expect(fixture.preset.modified.hidden).toBe(false);
    expect(fixture.root.__ccPreviewValid).toBe(false);
    expect(fixture.footer.applyBtn.disabled).toBe(true);
    expect(rows(fixture, 'positive')).toEqual(before);
    expect(legacy.querySelector('[data-processing-rule-operation]')).toBe(operation);
    expect(legacy.querySelector('[data-cc-dropdown]')).toBe(dropdown);

    // Preview submits the complete arrays, disabled rules included.
    await click(fixture.footer.previewBtn);
    expect(lastCall(PLAN_PATH).body.options).toEqual({
      positive: { rules: [
        { type: 'remove', text: 'masterwork, ', enabled: false },
        { type: 'replace', search: 'cat', replacement: 'dog', enabled: false },
      ] },
      negative: { rules: [{ type: 'append', text: ', lowres' }] },
    });

    // Re-enable both: the canonical form omits `enabled` again and the
    // fields are unchanged; the next Preview body reflects it.
    await click(toggleOf(legacy));
    await click(toggleOf(before[1]));
    await click(fixture.footer.previewBtn);
    expect(lastCall(PLAN_PATH).body.options.positive.rules).toEqual([
      { type: 'remove', text: 'masterwork, ' },
      { type: 'replace', search: 'cat', replacement: 'dog' },
    ]);
    expect(fixture.footer.applyBtn.disabled).toBe(false);
    await click(fixture.footer.applyBtn);
    expect(lastCall(APPLY_PATH).body.options).toEqual(lastCall(PLAN_PATH).body.options);
  });

  it('Apply receives disabled rules with enabled:false', async () => {
    const fixture = await open([PRESET]);
    await selectPreset(fixture, PRESET.id);
    await click(toggleOf(rows(fixture, 'negative')[0]));
    await click(fixture.footer.previewBtn);
    await click(fixture.footer.applyBtn);
    expect(lastCall(APPLY_PATH).body.options).toEqual({
      positive: { rules: [
        { type: 'remove', text: 'masterwork, ' },
        { type: 'replace', search: 'cat', replacement: 'dog', enabled: false },
      ] },
      negative: { rules: [{ type: 'append', text: ', lowres', enabled: false }] },
    });
  });

  it('a Preview that resolves after a toggle does not enable Apply for the newer draft', async () => {
    const fixture = await open([PRESET]);
    await selectPreset(fixture, PRESET.id);
    pendingPlans = [];
    fixture.footer.previewBtn.dispatch('click', { target: fixture.footer.previewBtn });
    await flush();
    expect(pendingPlans).toHaveLength(1);
    await click(toggleOf(rows(fixture, 'positive')[0]));
    pendingPlans.shift()();
    await flush();
    expect(fixture.root.__ccPreviewValid).toBe(false);
    expect(fixture.footer.applyBtn.disabled).toBe(true);
    expect(fixture.footer.plan.hidden).toBe(true);
    expect(fixture.footer.status.textContent).toBe('Workflow rules changed. Run Preview again.');
    expect(fixture.footer.previewBtn.disabled).toBe(false);
  });

  it('disabled rows stay editable and removable', async () => {
    const fixture = await open([PRESET]);
    await selectPreset(fixture, PRESET.id);
    const disabled = rows(fixture, 'positive')[1];
    const search = disabled.querySelector('[data-processing-rule-search]');
    search.value = 'cats';
    search.dispatch('input', { target: search });
    fixture.preset.updateBtn.dispatch('click');
    await flush();
    expect(lastCall('/processing/presets/21/replace').body.config.positive.rules[1])
      .toEqual({ type: 'replace', search: 'cats', replacement: 'dog', enabled: false });

    disabled.querySelector('[data-processing-remove-rule]').dispatch('click');
    expect(rows(fixture, 'positive')).toHaveLength(1);
    expect(rows(fixture, 'positive')[0].querySelector('[data-processing-rule-text]').value).toBe('masterwork, ');
  });

  it('saves, reloads, and updates enabled:false through the existing preset endpoints', async () => {
    const fixture = await open();
    const placeholder = rows(fixture, 'positive')[0];
    placeholder.querySelector('[data-processing-rule-text]').value = 'drop me';
    await click(toggleOf(placeholder));
    fixture.preset.saveBtn.dispatch('click');
    fixture.preset.nameInput.value = 'With disabled';
    fixture.preset.nameForm.dispatch('submit', { target: fixture.preset.nameForm });
    await flush();
    const create = lastCall('/processing/presets');
    expect(create.body.config.positive.rules).toEqual([{ type: 'remove', text: 'drop me', enabled: false }]);
    expect(fixture.preset.select.value).toBe('100');
    expect(fixture.root.__ccDirty).toBe(false);
    expect(fixture.preset.modified.hidden).toBe(true);

    // Switch away and back: the disabled state comes from the saved preset.
    await selectPreset(fixture, '');
    expect(rows(fixture, 'positive')).toHaveLength(0);
    await selectPreset(fixture, 100);
    const reloaded = rows(fixture, 'positive')[0];
    expect(toggleOf(reloaded).getAttribute('aria-pressed')).toBe('false');
    expect(reloaded.querySelector('[data-processing-rule-text]').value).toBe('drop me');

    await click(toggleOf(reloaded));
    fixture.preset.updateBtn.dispatch('click');
    await flush();
    expect(lastCall('/processing/presets/100/replace').body.config.positive.rules).toEqual([{ type: 'remove', text: 'drop me' }]);
    expect(fixture.preset.modified.hidden).toBe(true);
  });

  it('a failed Update keeps the toggled draft modified and unchanged', async () => {
    const fixture = await open([PRESET]);
    await selectPreset(fixture, PRESET.id);
    await click(toggleOf(rows(fixture, 'negative')[0]));
    fetchState.fetchMock.mockImplementationOnce(async () => ({
      ok: false, status: 500, json: async () => ({ ok: false, error: { code: 'INTERNAL', message: 'Preset could not be saved.' } }),
    }));
    fixture.preset.updateBtn.dispatch('click');
    await flush();
    expect(fixture.footer.error.hidden).toBe(false);
    expect(fixture.root.__ccDirty).toBe(true);
    expect(fixture.preset.modified.hidden).toBe(false);
    expect(toggleOf(rows(fixture, 'negative')[0]).getAttribute('aria-pressed')).toBe('false');
    expect(rows(fixture, 'negative')[0].querySelector('[data-processing-rule-text]').value).toBe(', lowres');
    expect(fetchState.presets.get('21').config.negative).toEqual([{ type: 'append', text: ', lowres' }]);
  });

  it('a toggle made while Update is pending keeps the newer draft modified', async () => {
    const fixture = await open([PRESET]);
    await selectPreset(fixture, PRESET.id);
    await click(toggleOf(rows(fixture, 'negative')[0]));
    const delegate = fetchState.fetchMock.getMockImplementation();
    let release;
    fetchState.fetchMock.mockImplementationOnce((url, init) => new Promise((resolve) => {
      release = () => resolve(delegate(url, init));
    }));
    fixture.preset.updateBtn.dispatch('click');
    await flush();
    await click(toggleOf(rows(fixture, 'positive')[0]));
    release();
    await flush();
    expect(lastCall('/processing/presets/21/replace').body.config.positive.rules[0]).toEqual({ type: 'remove', text: 'masterwork, ' });
    expect(fixture.root.__ccDirty).toBe(true);
    expect(fixture.preset.modified.hidden).toBe(false);
    expect(toggleOf(rows(fixture, 'positive')[0]).getAttribute('aria-pressed')).toBe('false');
  });

  describe('a pending Update keeps selection ownership', () => {
    const GENERAL = {
      id: 31, operationType: 'workflow-prompt', displayName: 'General', watermarkId: null,
      config: { positive: [{ type: 'remove', text: 'general, ' }], negative: [] },
    };
    const BENJI = {
      id: 32, operationType: 'workflow-prompt', displayName: 'Benji', watermarkId: null,
      config: { positive: [{ type: 'append', text: ', benji', enabled: false }], negative: [{ type: 'prepend', text: 'blurry, ' }] },
    };
    const ruleText = (fixture, side) => rows(fixture, side).map((row) => row.querySelector('[data-processing-rule-text]').value);

    function holdNextUpdate() {
      const delegate = fetchState.fetchMock.getMockImplementation();
      const held = {};
      fetchState.fetchMock.mockImplementationOnce((url, init) => new Promise((resolve) => {
        held.release = () => resolve(delegate(url, init));
        held.fail = () => resolve({
          ok: false, status: 500, json: async () => ({ ok: false, error: { code: 'INTERNAL', message: 'Preset could not be saved.' } }),
        });
      }));
      return held;
    }

    it('A: switching presets while an Update is pending keeps the new selection, its rules, and the next Update target', async () => {
      const fixture = await open([GENERAL, BENJI]);
      await selectPreset(fixture, GENERAL.id);
      rows(fixture, 'positive')[0].querySelector('[data-processing-rule-text]').value = 'general v2, ';
      const held = holdNextUpdate();
      fixture.preset.updateBtn.dispatch('click');
      await flush();

      await selectPreset(fixture, BENJI.id);
      held.release();
      await flush();

      // General was saved with what was sent; nothing else changed.
      expect(fetchState.presets.get('31').config.positive).toEqual({ rules: [{ type: 'remove', text: 'general v2, ' }] });
      expect(fetchState.presets.get('32').config).toEqual(BENJI.config);
      // Benji still owns the selector, the visible label, and the rows.
      expect(fixture.preset.select.value).toBe('32');
      expect(ruleText(fixture, 'positive')).toEqual([', benji']);
      expect(toggleOf(rows(fixture, 'positive')[0]).getAttribute('aria-pressed')).toBe('false');
      expect(ruleText(fixture, 'negative')).toEqual(['blurry, ']);
      expect(fixture.root.__ccDirty).toBe(false);
      expect(fixture.preset.modified.hidden).toBe(true);

      // The next Update targets Benji, never General.
      const replaceCallsBefore = fetchState.calls.filter((call) => call.url.endsWith('/replace')).length;
      fixture.preset.updateBtn.dispatch('click');
      await flush();
      const replaceCalls = fetchState.calls.filter((call) => call.url.endsWith('/replace'));
      expect(replaceCalls).toHaveLength(replaceCallsBefore + 1);
      expect(replaceCalls.at(-1).url).toBe('/processing/presets/32/replace');
      expect(replaceCalls.at(-1).body.config).toEqual({
        positive: { rules: [{ type: 'append', text: ', benji', enabled: false }] },
        negative: { rules: [{ type: 'prepend', text: 'blurry, ' }] },
      });
      expect(fetchState.presets.get('31').config.positive).toEqual({ rules: [{ type: 'remove', text: 'general v2, ' }] });
    });

    it('B: staying on the preset settles the pending Update normally', async () => {
      const fixture = await open([GENERAL, BENJI]);
      await selectPreset(fixture, GENERAL.id);
      await click(toggleOf(rows(fixture, 'positive')[0]));
      expect(fixture.preset.modified.hidden).toBe(false);
      const held = holdNextUpdate();
      fixture.preset.updateBtn.dispatch('click');
      await flush();
      held.release();
      await flush();

      expect(lastCall('/processing/presets/31/replace').body.config.positive.rules).toEqual([{ type: 'remove', text: 'general, ', enabled: false }]);
      expect(fixture.preset.select.value).toBe('31');
      expect(fixture.root.__ccDirty).toBe(false);
      expect(fixture.preset.modified.hidden).toBe(true);
      expect(fixture.footer.status.textContent).toBe('Preset updated.');
    });

    it('D: a failed pending Update after switching keeps the new selection and draft and shows the error', async () => {
      const fixture = await open([GENERAL, BENJI]);
      await selectPreset(fixture, GENERAL.id);
      const held = holdNextUpdate();
      fixture.preset.updateBtn.dispatch('click');
      await flush();
      await selectPreset(fixture, BENJI.id);
      await click(toggleOf(rows(fixture, 'negative')[0]));
      held.fail();
      await flush();

      expect(fixture.footer.error.hidden).toBe(false);
      expect(fixture.preset.select.value).toBe('32');
      expect(fixture.root.__ccDirty).toBe(true);
      expect(fixture.preset.modified.hidden).toBe(false);
      expect(toggleOf(rows(fixture, 'negative')[0]).getAttribute('aria-pressed')).toBe('false');
      expect(fetchState.presets.get('31').config).toEqual(GENERAL.config);
    });
  });

  it('exports marked v2 bundles with enabled:false and imports v1 and v2 workflow bundles', async () => {
    let exportedBlob;
    vi.stubGlobal('URL', {
      createObjectURL: vi.fn((blob) => { exportedBlob = blob; return 'blob:creatorcrate-workflow'; }),
      revokeObjectURL: vi.fn(),
    });
    const fixture = await open([PRESET]);
    fixture.preset.exportBtn.dispatch('click');
    await flush();
    const exported = JSON.parse(await exportedBlob.text());
    expect(exported.creatorcrate).toBe('processing-presets');
    expect(exported.version).toBe(2);
    expect(exported.presets[0].config).toEqual(PRESET.config);

    const importBundle = async (bundle) => {
      fixture.preset.importInput.files = [{ text: async () => JSON.stringify(bundle) }];
      fixture.preset.importInput.dispatch('change', { target: fixture.preset.importInput });
      // A keyed import (issue, deliver, refresh) settles over several turns.
      for (let i = 0; i < 3; i += 1) await flush();
    };
    await importBundle(exported);
    expect(fixture.footer.error.hidden).toBe(true);
    const v2Import = lastCall('/processing/presets/import');
    expect(v2Import.body.version).toBe(2);
    expect(v2Import.body.presets[0].config).toEqual(PRESET.config);

    await importBundle({
      creatorcrate: 'processing-presets', version: 1, operationType: 'workflow-prompt',
      presets: [{ displayName: 'Legacy', config: { positive: [{ type: 'append', text: 'x', enabled: true }], negative: [] } }],
    });
    expect(fixture.footer.error.hidden).toBe(true);
    const v1Import = lastCall('/processing/presets/import');
    expect(v1Import.body.version).toBe(2);
    expect(v1Import.body.presets[0].config).toEqual({ positive: [{ type: 'append', text: 'x' }], negative: [] });
    const legacyId = Array.from(fetchState.presets.values()).find((preset) => preset.displayName === 'Legacy').id;
    await selectPreset(fixture, legacyId);
    expect(toggleOf(rows(fixture, 'positive')[0]).getAttribute('aria-pressed')).toBe('true');
  });

  it('rejects unsupported workflow versions and invalid enabled values without touching the draft', async () => {
    const fixture = await open([PRESET]);
    await selectPreset(fixture, PRESET.id);
    await click(toggleOf(rows(fixture, 'positive')[0]));
    const snapshot = () => JSON.stringify(rows(fixture, 'positive').map((row) => [
      row.querySelector('[data-processing-rule-operation]').value,
      row.querySelector('[data-processing-rule-text]').value,
      toggleOf(row).getAttribute('aria-pressed'),
    ]));
    const draft = snapshot();
    const bad = [
      { creatorcrate: 'processing-presets', version: 3, operationType: 'workflow-prompt', presets: [] },
      { creatorcrate: 'processing-presets', version: 0, operationType: 'workflow-prompt', presets: [] },
      { creatorcrate: 'processing-presets', version: 2, operationType: 'workflow-prompt', presets: [
        { displayName: 'Bad', config: { positive: [{ type: 'remove', text: 'x', enabled: 'false' }] } },
      ] },
      { creatorcrate: 'processing-presets', version: 2, operationType: 'workflow-prompt', presets: [
        { displayName: 'Bad', config: { positive: [{ type: 'replace', search: 'a', replacement: 'b', enabled: null }] } },
      ] },
      { creatorcrate: 'processing-presets', version: 2, operationType: 'workflow-prompt', presets: [
        { displayName: 'Bad', config: { positive: [{ type: 'remove', text: 'x', disabled: true }] } },
      ] },
    ];
    for (const bundle of bad) {
      fixture.preset.importInput.files = [{ text: async () => JSON.stringify(bundle) }];
      fixture.preset.importInput.dispatch('change', { target: fixture.preset.importInput });
      await flush();
      expect(fixture.footer.error.hidden).toBe(false);
    }
    expect(fetchState.calls.some((call) => call.url === '/processing/presets/import')).toBe(false);
    expect(fixture.root.__ccDirty).toBe(true);
    expect(fixture.preset.select.value).toBe(String(PRESET.id));
    expect(snapshot()).toBe(draft);
  });

  it('keeps Convert bundles on v1 only', async () => {
    const convert = buildConvertRoot(doc);
    enhanceProcessingDialogs(doc);
    doc.dispatch('click', { target: convert.trigger });
    await flush();
    const importConvert = async (version) => {
      convert.preset.importInput.files = [{ text: async () => JSON.stringify({
        creatorcrate: 'processing-presets', version, operationType: 'convert',
        presets: [{ displayName: 'C', config: { format: 'webp', originalHandling: 'keep' } }],
      }) }];
      convert.preset.importInput.dispatch('change', { target: convert.preset.importInput });
      await flush();
    };
    for (const version of [2, 3]) {
      await importConvert(version);
      expect(convert.footer.errorText.textContent).toBe('This processing preset bundle version is unsupported.');
    }
    expect(fetchState.calls.some((call) => call.url === '/processing/presets/import')).toBe(false);
    await importConvert(1);
    expect(lastCall('/processing/presets/import').body.version).toBe(1);
  });

  describe('row reordering through the shared dedicated-reorder helper', () => {
    const ORDERED = {
      id: 41, operationType: 'workflow-prompt', displayName: 'Ordered', watermarkId: null,
      config: {
        positive: [
          { type: 'remove', text: 'a, ' },
          { type: 'replace', search: 'cat', replacement: 'dog', enabled: false },
          { type: 'append', text: ', c' },
        ],
        negative: [{ type: 'prepend', text: 'n1, ' }, { type: 'append', text: ', n2' }],
      },
    };
    const OTHER = {
      id: 42, operationType: 'workflow-prompt', displayName: 'Other', watermarkId: null,
      config: { positive: [{ type: 'remove', text: 'x, ' }, { type: 'remove', text: 'y, ' }], negative: [] },
    };
    const key = (row, name) => row.querySelector(`[data-processing-rule-${name}]`);
    const summary = (row) => {
      const type = key(row, 'operation').value;
      const value = type === 'replace' ? `${key(row, 'search').value}>${key(row, 'replacement').value}` : key(row, 'text').value;
      return `${type}:${value}${row.hasAttribute('data-processing-rule-disabled') ? ':off' : ''}`;
    };
    const order = (fixture, side) => rows(fixture, side).map(summary);
    const press = (row, keyName, target = row) => row.dispatch('keydown', { target, key: keyName });
    // Simulates the helper's native-drag sequence on the shim: dragstart on
    // the row, dragover/drop on a destination row (lower half = after).
    const drag = (fixture, side, from, { to, after = false, toSide = side, cancel = false }) => {
      const source = rows(fixture, side)[from];
      const start = source.dispatch('dragstart', { target: source, dataTransfer: null });
      if (start.defaultPrevented || cancel) {
        source.dispatch('dragend', { target: source });
        return start;
      }
      const target = rows(fixture, toSide)[to];
      target.getBoundingClientRect = () => ({ top: 0, height: 10 });
      const point = { target, clientY: after ? 9 : 1, dataTransfer: null };
      target.dispatch('dragover', point);
      target.dispatch('drop', point);
      source.dispatch('dragend', { target: source });
      return start;
    };
    async function openOrdered(seed = [ORDERED, OTHER]) {
      // Mirrors the template's per-list screen-reader live region.
      const fixture = await open(seed, (built) => ['positive', 'negative'].forEach((side) => {
        const live = makeNode('p', { 'data-processing-rule-reorder-live': '', role: 'status' });
        built.sides[side].section.appendChild(live);
        built.sides[side].live = live;
      }));
      await selectPreset(fixture, ORDERED.id);
      return fixture;
    }

    it('makes each list reorderable from the row itself, by keyboard, without leaving its list', async () => {
      const fixture = await openOrdered();
      const positive = rows(fixture, 'positive').slice();
      for (const row of [...positive, ...rows(fixture, 'negative')]) {
        expect(row.draggable).toBe(true);
        expect(row.tabIndex).toBe(0);
        expect(row.dataset.processingRuleKey).toMatch(/^rule-\d+$/);
      }
      expect(positive[0].getAttribute('aria-label')).toBe('Positive rule');
      expect(rows(fixture, 'negative')[0].getAttribute('aria-label')).toBe('Negative rule');
      expect(positive.map((row) => row.getAttribute('aria-posinset'))).toEqual(['1', '2', '3']);
      expect(fixture.preset.modified.hidden).toBe(true);
      expect(fixture.root.__ccDirty).toBe(false);

      // Boundary moves are ineffective and leave the draft clean.
      press(positive[0], 'ArrowUp');
      press(positive[0], 'Home');
      press(positive[2], 'End');
      expect(fixture.root.__ccDirty).toBe(false);
      expect(fixture.preset.modified.hidden).toBe(true);

      // Keys typed inside the row's controls keep their ordinary meaning.
      const keyFromInput = press(positive[0], 'ArrowDown', key(positive[0], 'text'));
      expect(keyFromInput.defaultPrevented).toBe(false);
      expect(rows(fixture, 'positive')).toEqual(positive);

      press(positive[0], 'ArrowDown');
      expect(order(fixture, 'positive')).toEqual(['replace:cat>dog:off', 'remove:a, ', 'append:, c']);
      expect(positive[0].focused).toBe(true);
      expect(positive[0].getAttribute('aria-posinset')).toBe('2');
      expect(fixture.sides.positive.live.textContent).toBe('Positive rule moved to position 2 of 3.');
      expect(fixture.root.__ccDirty).toBe(true);
      expect(fixture.preset.modified.hidden).toBe(false);

      press(positive[0], 'End');
      expect(order(fixture, 'positive')).toEqual(['replace:cat>dog:off', 'append:, c', 'remove:a, ']);
      press(positive[0], 'Home');
      press(positive[2], 'ArrowUp');
      expect(order(fixture, 'positive')).toEqual(['remove:a, ', 'append:, c', 'replace:cat>dog:off']);
      // The other list never moved.
      expect(order(fixture, 'negative')).toEqual(['prepend:n1, ', 'append:, n2']);
      expect(fixture.sides.negative.live.textContent).toBe('');
    });

    it('drags rows within a list, keeps every value with its row, and serializes the new order', async () => {
      const fixture = await openOrdered();
      await click(fixture.footer.previewBtn);
      expect(fixture.footer.applyBtn.disabled).toBe(false);
      const disabledRow = rows(fixture, 'positive')[1];
      const operation = key(disabledRow, 'operation');
      const dropdown = disabledRow.querySelector('[data-cc-dropdown]');
      const dropdownIds = disabledRow.querySelectorAll('[id]').map((node) => node.id);

      // Canceled, self and cross-list drags change nothing and stay clean.
      drag(fixture, 'positive', 0, { cancel: true });
      drag(fixture, 'positive', 0, { to: 0, after: true });
      drag(fixture, 'positive', 0, { to: 1, toSide: 'negative' });
      expect(order(fixture, 'positive')).toEqual(['remove:a, ', 'replace:cat>dog:off', 'append:, c']);
      expect(order(fixture, 'negative')).toEqual(['prepend:n1, ', 'append:, n2']);
      expect(fixture.root.__ccDirty).toBe(false);
      expect(fixture.footer.applyBtn.disabled).toBe(false);
      for (const row of [...rows(fixture, 'positive'), ...rows(fixture, 'negative')]) {
        expect(row.classList.contains('is-dragging')).toBe(false);
        expect(row.classList.contains('is-drop-before') || row.classList.contains('is-drop-after')).toBe(false);
      }

      drag(fixture, 'positive', 1, { to: 2, after: true });
      expect(order(fixture, 'positive')).toEqual(['remove:a, ', 'append:, c', 'replace:cat>dog:off']);
      expect(rows(fixture, 'positive')[2]).toBe(disabledRow);
      expect(key(disabledRow, 'operation')).toBe(operation);
      expect(disabledRow.querySelector('[data-cc-dropdown]')).toBe(dropdown);
      expect(disabledRow.querySelector('[data-cc-dropdown-summary-current]').textContent).toBe('Replace');
      expect(disabledRow.querySelectorAll('[id]').map((node) => node.id)).toEqual(dropdownIds);
      expect(disabledRow.classList.contains('is-dragging')).toBe(false);
      expect(fixture.root.__ccDirty).toBe(true);
      expect(fixture.preset.modified.hidden).toBe(false);
      expect(fixture.root.__ccPreviewValid).toBe(false);
      expect(fixture.footer.applyBtn.disabled).toBe(true);

      // The moved disabled rule still toggles and edits in place.
      await click(toggleOf(disabledRow));
      await click(toggleOf(disabledRow));
      expect(toggleOf(disabledRow).getAttribute('aria-pressed')).toBe('false');

      await click(fixture.footer.previewBtn);
      const expected = {
        positive: { rules: [
          { type: 'remove', text: 'a, ' },
          { type: 'append', text: ', c' },
          { type: 'replace', search: 'cat', replacement: 'dog', enabled: false },
        ] },
        negative: { rules: [{ type: 'prepend', text: 'n1, ' }, { type: 'append', text: ', n2' }] },
      };
      expect(lastCall(PLAN_PATH).body.options).toEqual(expected);
      await click(fixture.footer.applyBtn);
      expect(lastCall(APPLY_PATH).body.options).toEqual(expected);
    });

    it('does not start a drag from the operation dropdown, text inputs, toggle, or X', async () => {
      const fixture = await openOrdered();
      const row = rows(fixture, 'positive')[0];
      const controls = [
        row.querySelector('summary'),
        row.querySelector('input[type="radio"]'),
        key(row, 'text'),
        toggleOf(row),
        row.querySelector('[data-processing-remove-rule]'),
      ];
      for (const control of controls) {
        // The browser spec covers Chromium's retargeted dragstart; here the
        // control is the drag origin and the helper's exclusion must refuse it.
        const start = control.dispatch('dragstart', { target: control, dataTransfer: null });
        expect(start.defaultPrevented).toBe(true);
        expect(row.classList.contains('is-dragging')).toBe(false);
      }
      expect(drag(fixture, 'positive', 0, { to: 1, after: true }).defaultPrevented).toBe(false);
      expect(order(fixture, 'positive')).toEqual(['replace:cat>dog:off', 'remove:a, ', 'append:, c']);

      await click(toggleOf(row));
      expect(toggleOf(row).getAttribute('aria-pressed')).toBe('false');
      row.querySelector('[data-processing-remove-rule]').dispatch('click');
      expect(order(fixture, 'positive')).toEqual(['replace:cat>dog:off', 'append:, c']);
    });

    it('follows added, removed, emptied, and reloaded rows without duplicate movement', async () => {
      const fixture = await openOrdered();
      // Added row joins the list and can be moved.
      fixture.sides.positive.addButton.dispatch('click');
      const added = rows(fixture, 'positive')[3];
      key(added, 'text').value = 'new';
      press(added, 'Home');
      expect(order(fixture, 'positive')).toEqual(['remove:new', 'remove:a, ', 'replace:cat>dog:off', 'append:, c']);
      expect(added.getAttribute('aria-setsize')).toBe('4');

      // A row removed mid-drag can neither be reinserted nor serve as a target.
      const departing = rows(fixture, 'positive')[1];
      departing.dispatch('dragstart', { target: departing, dataTransfer: null });
      departing.querySelector('[data-processing-remove-rule]').dispatch('click');
      const target = rows(fixture, 'positive')[0];
      target.dispatch('dragover', { target, clientY: 1 });
      target.dispatch('drop', { target, clientY: 1 });
      expect(order(fixture, 'positive')).toEqual(['remove:new', 'replace:cat>dog:off', 'append:, c']);
      expect(rows(fixture, 'positive').map((row) => row.getAttribute('aria-setsize'))).toEqual(['3', '3', '3']);
      expect(rows(fixture, 'positive').some((row) => row.classList.contains('is-drop-before'))).toBe(false);

      // Empty list, then a later row; a single row is a no-op.
      await selectPreset(fixture, '');
      expect(rows(fixture, 'positive')).toHaveLength(0);
      fixture.sides.positive.addButton.dispatch('click');
      const single = rows(fixture, 'positive')[0];
      press(single, 'ArrowDown');
      press(single, 'End');
      fixture.sides.positive.addButton.dispatch('click');
      key(single, 'text').value = 'first';
      press(single, 'ArrowDown');
      expect(order(fixture, 'positive')).toEqual(['remove:', 'remove:first']);

      // Reopening and reselecting re-runs the lifecycle without stacking listeners.
      doc.dispatch('click', { target: fixture.trigger });
      await flush();
      doc.dispatch('click', { target: fixture.trigger });
      await flush();
      await selectPreset(fixture, OTHER.id);
      await selectPreset(fixture, ORDERED.id);
      const first = rows(fixture, 'positive')[0];
      press(first, 'ArrowDown');
      expect(order(fixture, 'positive')).toEqual(['replace:cat>dog:off', 'remove:a, ', 'append:, c']);
      const live = fixture.sides.positive.live;
      expect(live.textContent).toBe('Positive rule moved to position 2 of 3.');
    });

    it('closing the dialog mid-drag clears the drag appearance through the helper', async () => {
      const fixture = await openOrdered();
      const row = rows(fixture, 'positive')[0];
      row.dispatch('dragstart', { target: row, dataTransfer: null });
      const target = rows(fixture, 'positive')[1];
      target.dispatch('dragover', { target, clientY: 1 });
      expect(row.classList.contains('is-dragging')).toBe(true);
      expect(fixture.sides.positive.list.classList.contains('is-dragging')).toBe(true);
      expect(target.classList.contains('is-drop-before')).toBe(true);
      fixture.dialog.dispatch('close');
      expect(row.classList.contains('is-dragging')).toBe(false);
      expect(fixture.sides.positive.list.classList.contains('is-dragging')).toBe(false);
      expect(target.classList.contains('is-drop-before')).toBe(false);
      expect(order(fixture, 'positive')).toEqual(['remove:a, ', 'replace:cat>dog:off', 'append:, c']);
      expect(fixture.root.__ccDirty).toBe(false);
    });

    it('saves, updates, reloads, switches, exports, and imports the reordered arrays', async () => {
      let exportedBlob;
      vi.stubGlobal('URL', {
        createObjectURL: vi.fn((blob) => { exportedBlob = blob; return 'blob:creatorcrate-workflow'; }),
        revokeObjectURL: vi.fn(),
      });
      const fixture = await openOrdered();
      press(rows(fixture, 'positive')[2], 'Home');
      press(rows(fixture, 'negative')[0], 'ArrowDown');
      const reordered = {
        positive: [
          { type: 'append', text: ', c' },
          { type: 'remove', text: 'a, ' },
          { type: 'replace', search: 'cat', replacement: 'dog', enabled: false },
        ],
        negative: [{ type: 'append', text: ', n2' }, { type: 'prepend', text: 'n1, ' }],
      };

      fixture.preset.updateBtn.dispatch('click');
      await flush();
      expect(lastCall('/processing/presets/41/replace').body.config).toEqual({
        positive: { rules: reordered.positive }, negative: { rules: reordered.negative },
      });
      expect(fixture.root.__ccDirty).toBe(false);
      expect(fixture.preset.modified.hidden).toBe(true);

      press(rows(fixture, 'positive')[0], 'End');
      fixture.preset.saveBtn.dispatch('click');
      fixture.preset.nameInput.value = 'Ordered copy';
      fixture.preset.nameForm.dispatch('submit', { target: fixture.preset.nameForm });
      await flush();
      const copyPositive = [reordered.positive[1], reordered.positive[2], reordered.positive[0]];
      expect(lastCall('/processing/presets').body.config.positive.rules).toEqual(copyPositive);

      // Each preset reloads its own saved order.
      await selectPreset(fixture, OTHER.id);
      expect(order(fixture, 'positive')).toEqual(['remove:x, ', 'remove:y, ']);
      await selectPreset(fixture, ORDERED.id);
      expect(order(fixture, 'positive')).toEqual(['append:, c', 'remove:a, ', 'replace:cat>dog:off']);
      expect(order(fixture, 'negative')).toEqual(['append:, n2', 'prepend:n1, ']);
      expect(fixture.root.__ccDirty).toBe(false);
      await selectPreset(fixture, 100);
      expect(order(fixture, 'positive')).toEqual(['remove:a, ', 'replace:cat>dog:off', 'append:, c']);

      fixture.preset.exportBtn.dispatch('click');
      await flush();
      const exported = JSON.parse(await exportedBlob.text());
      const exportedOrdered = exported.presets.find((preset) => preset.displayName === 'Ordered');
      const normalize = (rules) => rules.rules ?? rules;
      expect(normalize(exportedOrdered.config.positive)).toEqual(reordered.positive);
      expect(normalize(exportedOrdered.config.negative)).toEqual(reordered.negative);

      fixture.preset.importInput.files = [{ text: async () => JSON.stringify({
        creatorcrate: 'processing-presets', version: 2, operationType: 'workflow-prompt',
        presets: [{ displayName: 'Imported order', config: { positive: reordered.positive, negative: reordered.negative } }],
      }) }];
      fixture.preset.importInput.dispatch('change', { target: fixture.preset.importInput });
      await flush();
      expect(lastCall('/processing/presets/import').body.presets[0].config.positive).toEqual(reordered.positive);
      const importedId = Array.from(fetchState.presets.values()).find((preset) => preset.displayName === 'Imported order').id;
      await selectPreset(fixture, importedId);
      expect(order(fixture, 'positive')).toEqual(['append:, c', 'remove:a, ', 'replace:cat>dog:off']);
      const moved = rows(fixture, 'positive')[0];
      press(moved, 'ArrowDown');
      expect(rows(fixture, 'positive')[1]).toBe(moved);
    });

    it('a reorder during a pending Preview or Update defeats neither stale-response guard', async () => {
      const fixture = await openOrdered();
      pendingPlans = [];
      fixture.footer.previewBtn.dispatch('click', { target: fixture.footer.previewBtn });
      await flush();
      expect(pendingPlans).toHaveLength(1);
      press(rows(fixture, 'positive')[0], 'ArrowDown');
      pendingPlans.shift()();
      await flush();
      pendingPlans = null;
      expect(fixture.root.__ccPreviewValid).toBe(false);
      expect(fixture.footer.applyBtn.disabled).toBe(true);
      expect(fixture.footer.status.textContent).toBe('Workflow rules changed. Run Preview again.');

      // Update sends the order at click time; a later reorder stays a modified draft.
      const delegate = fetchState.fetchMock.getMockImplementation();
      let release;
      fetchState.fetchMock.mockImplementationOnce((url, init) => new Promise((resolve) => {
        release = () => resolve(delegate(url, init));
      }));
      fixture.preset.updateBtn.dispatch('click');
      await flush();
      drag(fixture, 'negative', 0, { to: 1, after: true });
      release();
      await flush();
      expect(lastCall('/processing/presets/41/replace').body.config.negative.rules)
        .toEqual([{ type: 'prepend', text: 'n1, ' }, { type: 'append', text: ', n2' }]);
      expect(order(fixture, 'negative')).toEqual(['append:, n2', 'prepend:n1, ']);
      expect(fixture.root.__ccDirty).toBe(true);
      expect(fixture.preset.modified.hidden).toBe(false);

      // A failed Update keeps the reordered draft and its Modified state.
      fetchState.fetchMock.mockImplementationOnce(async () => ({
        ok: false, status: 500, json: async () => ({ ok: false, error: { code: 'INTERNAL', message: 'Preset could not be saved.' } }),
      }));
      fixture.preset.updateBtn.dispatch('click');
      await flush();
      expect(fixture.footer.error.hidden).toBe(false);
      expect(order(fixture, 'negative')).toEqual(['append:, n2', 'prepend:n1, ']);
      expect(order(fixture, 'positive')).toEqual(['replace:cat>dog:off', 'remove:a, ', 'append:, c']);
      expect(fixture.root.__ccDirty).toBe(true);
      expect(fixture.preset.modified.hidden).toBe(false);
    });
  });
});
