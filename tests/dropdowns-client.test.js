import { describe, expect, it } from 'vitest';
import {
  enhanceDropdowns,
  syncCreatorCrateDropdownFromNative,
  writeCreatorCrateDropdownThumbnail,
} from '../src/static/client/dropdowns.js';

/*
 * A small DOM with the semantics these tests depend on: text nodes, tree order,
 * and labels that activate the first element with the id in their `for`, so two
 * options that share an id misdirect a press exactly as they do in a browser.
 */
const SELECTOR_PART = /([a-z]+)|\.([\w-]+)|\[([\w-]+)(?:="([^"]*)")?\]|:(checked)/gy;

function matchesCompound(element, selector) {
  SELECTOR_PART.lastIndex = 0;
  let at = 0;
  while (at < selector.length) {
    const part = SELECTOR_PART.exec(selector);
    if (!part) throw new Error(`Unsupported selector: ${selector}`);
    at = SELECTOR_PART.lastIndex;
    const [, tag, className, attribute, value, checked] = part;
    if (tag && element.tagName !== tag.toUpperCase()) return false;
    if (className && !element.classList.contains(className)) return false;
    if (attribute && !element.hasAttribute(attribute)) return false;
    if (value !== undefined && element.getAttribute(attribute) !== value) return false;
    if (checked && !element.checked) return false;
  }
  return true;
}

class TextNode {
  constructor(value) {
    this.nodeType = 3;
    this.nodeValue = String(value);
    this.parentNode = null;
  }

  get textContent() { return this.nodeValue; }
}

class Element {
  constructor(tag, ownerDocument) {
    Object.assign(this, {
      nodeType: 1, tagName: tag.toUpperCase(), ownerDocument, parentNode: null, childNodes: [], attributes: new Map(), checked: false, open: false, disabled: false, dataset: {},
    });
    this.classList = {
      contains: (name) => (this.getAttribute('class') ?? '').split(/\s+/).includes(name),
      toggle: (name, force) => {
        const names = new Set((this.getAttribute('class') ?? '').split(/\s+/).filter(Boolean));
        if (force) names.add(name); else names.delete(name);
        this.setAttribute('class', [...names].join(' '));
      },
    };
  }

  get children() { return this.childNodes.filter((node) => node.nodeType === 1); }

  get parentElement() { return this.parentNode; }

  get isConnected() { return this === this.ownerDocument.root || Boolean(this.parentNode?.isConnected); }

  get nextSibling() { return this.parentNode?.childNodes[this.parentNode.childNodes.indexOf(this) + 1] ?? null; }

  get id() { return this.getAttribute('id') ?? ''; }

  get className() { return this.getAttribute('class') ?? ''; }

  set className(value) { this.setAttribute('class', value); }

  get type() { return this.getAttribute('type') ?? ''; }

  get options() { return this.querySelectorAll('option'); }

  get value() {
    if (this.tagName !== 'SELECT') return this.getAttribute('value') ?? '';
    return (this.options.find((option) => option.selected) ?? this.options[0])?.value ?? '';
  }

  set value(value) {
    if (this.tagName !== 'SELECT') { this.setAttribute('value', value); return; }
    const chosen = this.options.find((option) => option.value === String(value));
    this.options.forEach((option) => { option.selected = option === chosen; });
  }

  get textContent() { return this.childNodes.map((node) => node.textContent).join(''); }

  set textContent(value) { this.replaceChildren(...(String(value) === '' ? [] : [new TextNode(value)])); }

  getAttribute(name) { return this.attributes.get(name) ?? null; }

  hasAttribute(name) { return this.attributes.has(name); }

  setAttribute(name, value) { this.attributes.set(name, String(value)); }

  removeAttribute(name) { this.attributes.delete(name); }

  remove() {
    if (!this.parentNode) return;
    this.parentNode.childNodes.splice(this.parentNode.childNodes.indexOf(this), 1);
    this.parentNode = null;
    if (this.ownerDocument.activeElement && !this.ownerDocument.activeElement.isConnected) this.ownerDocument.activeElement = null;
  }

  insertBefore(node, reference) {
    node.remove?.();
    const at = reference ? this.childNodes.indexOf(reference) : this.childNodes.length;
    if (at < 0) throw new Error('NotFoundError');
    this.childNodes.splice(at, 0, node);
    node.parentNode = this;
    return node;
  }

  appendChild(node) { return this.insertBefore(node, null); }

  append(...nodes) { nodes.forEach((node) => this.appendChild(typeof node === 'string' ? new TextNode(node) : node)); }

  replaceChildren(...nodes) {
    this.childNodes.forEach((node) => { node.parentNode = null; });
    this.childNodes = [];
    this.append(...nodes);
  }

  matches(selector) { return selector.split(',').some((part) => matchesCompound(this, part.trim())); }

  closest(selector) { return this.matches(selector) ? this : this.parentNode?.closest(selector) ?? null; }

  querySelectorAll(selector) {
    return this.children.flatMap((child) => [...(child.matches(selector) ? [child] : []), ...child.querySelectorAll(selector)]);
  }

  querySelector(selector) { return this.querySelectorAll(selector)[0] ?? null; }

  addEventListener() {}

  focus() { this.ownerDocument.activeElement = this; }
}

function createDocument() {
  const listeners = [];
  const document = {
    activeElement: null,
    createElement: (tag) => new Element(tag, document),
    addEventListener: (type, listener) => listeners.push({ type, listener }),
    dispatch(type, target) {
      const event = { type, target, preventDefault() {}, stopPropagation() {} };
      listeners.filter((entry) => entry.type === type).forEach((entry) => entry.listener(event));
    },
    querySelectorAll: (selector) => document.root.querySelectorAll(selector),
    querySelector: (selector) => document.root.querySelector(selector),
  };
  document.root = new Element('body', document);
  return document;
}

function element(document, tag, attributes = {}, ...children) {
  const node = document.createElement(tag);
  Object.entries(attributes).forEach(([name, value]) => node.setAttribute(name, value));
  node.append(...children);
  return node;
}

function nativeOption(document, { value, label, disabled = false }) {
  const option = element(document, 'option', { value }, label);
  option.disabled = disabled;
  return option;
}

/** The markup of the dropdown macro with a native select, before enhancement. */
function mount(entries, { mode = 'single', id = 'preset', searchable = false, selectAll = false, rendered = [], selected } = {}) {
  const document = createDocument();
  const select = element(document, 'select', { 'data-cc-dropdown-native-select': '', id: `${id}-native` }, ...entries.map((entry) => nativeOption(document, entry)));
  if (selected !== undefined) select.value = selected;
  const list = element(document, 'div', searchable ? { 'data-cc-dropdown-option-list': '' } : { class: 'asset-filter-multiselect-panel', id: `${id}-options` });
  const panel = searchable
    ? element(document, 'div', { class: 'asset-filter-multiselect-panel', id: `${id}-options` }, element(document, 'input', { type: 'search', 'data-cc-dropdown-search': '' }), list)
    : list;
  if (selectAll) {
    list.append(element(document, 'div', { class: 'asset-filter-multiselect-option' }, element(document, 'label', { for: `${id}-option-select-all` },
      element(document, 'input', { id: `${id}-option-select-all`, type: 'checkbox', value: 'all', 'data-cc-dropdown-select-all': '' }), element(document, 'span', {}, 'Select all'))));
  }
  list.append(...rendered.map((build) => build(document)));
  const details = element(
    document,
    'details',
    { id, 'data-cc-dropdown': '', 'data-cc-dropdown-mode': mode, ...(searchable ? { 'data-cc-dropdown-searchable': '' } : {}), ...(selectAll ? { 'data-cc-dropdown-select-all': 'all' } : {}) },
    element(document, 'summary', { 'aria-controls': `${id}-options`, 'aria-label': 'Preset filter: ' }, element(document, 'span', { 'data-cc-dropdown-summary-current': '' })),
    panel,
  );
  document.root.append(element(document, 'fieldset', {}, select, details));
  enhanceDropdowns(document);

  const inputs = () => details.querySelectorAll('input').filter((input) => input.type !== 'search');
  const labelOf = (input) => input.closest('label').textContent.replace(/\s+/g, ' ').trim();
  const toggle = (input) => {
    if (input.disabled) return;
    input.checked = input.type === 'radio' ? true : !input.checked;
    document.dispatch('change', input);
  };
  return {
    document, select, details, list, inputs, labelOf,
    names: () => inputs().map(labelOf),
    ids: () => inputs().map((input) => input.id),
    inputOf: (name) => inputs().find((input) => labelOf(input) === name),
    trigger: () => details.querySelector('[data-cc-dropdown-summary-current]').textContent,
    summary: details.querySelector('summary'),
    /** Refills the native select as the pages do after a list was loaded again. */
    refresh(next) {
      const { value } = select;
      select.replaceChildren(...next.map((entry) => nativeOption(document, entry)));
      if (next.some((entry) => entry.value === value)) select.value = value;
      syncCreatorCrateDropdownFromNative(select);
    },
    click(name) {
      const label = details.querySelectorAll('label').find((node) => node.textContent.replace(/\s+/g, ' ').trim() === name);
      toggle(document.querySelectorAll('[id]').find((node) => node.id === label.getAttribute('for')));
    },
    pressSpace(name) {
      const input = this.inputOf(name);
      input.focus();
      toggle(document.activeElement);
    },
  };
}

const CUSTOM = { value: '', label: 'Custom' };
const DELETE_ORIGINALS = { value: '1', label: 'WebP 85 — Delete Originals' };
const MOVE_ORIGINALS = { value: '2', label: 'WebP 85 — Move Originals' };
const NEW_PRESET = { value: '9', label: 'A New Preset' };

function expectSoundReferences(view) {
  const ids = view.document.querySelectorAll('[id]').map((node) => node.id);
  expect(new Set(ids).size).toBe(ids.length);
  view.details.querySelectorAll('label').forEach((label) => {
    expect(label.getAttribute('for')).toBe(label.querySelector('input').id);
  });
  // The options are native radios and checkboxes that take focus themselves; an
  // active-descendant reference is only valid while it names an existing element.
  view.document.querySelectorAll('[aria-activedescendant]').forEach((node) => {
    expect(ids).toContain(node.getAttribute('aria-activedescendant'));
  });
  expect(ids).toContain(view.summary.getAttribute('aria-controls'));
}

function expectEveryOptionSelectable(view, entries) {
  for (const entry of entries) {
    for (const act of ['click', 'pressSpace']) {
      view[act](entries.find((other) => other !== entry).label);
      view[act](entry.label);
      expect(view.select.value).toBe(entry.value);
      expect(view.inputs().filter((input) => input.checked).map(view.labelOf)).toEqual([entry.label]);
      expect(view.trigger()).toBe(entry.label);
    }
  }
}

describe('option identity across refreshes of a native-backed dropdown', () => {
  it('chooses the pressed option after one that sorts first was inserted', () => {
    const view = mount([CUSTOM]);
    view.refresh([CUSTOM, DELETE_ORIGINALS, MOVE_ORIGINALS]);
    view.click(MOVE_ORIGINALS.label);

    view.refresh([CUSTOM, NEW_PRESET, DELETE_ORIGINALS, MOVE_ORIGINALS]);
    expect(view.select.value).toBe(MOVE_ORIGINALS.value);
    expect(view.trigger()).toBe(MOVE_ORIGINALS.label);

    view.click(NEW_PRESET.label);
    expect(view.trigger()).toBe(NEW_PRESET.label);
    expect(view.select.value).toBe(NEW_PRESET.value);
    expect(view.document.activeElement).toBe(view.summary);
    expect(view.names()).toEqual(['Custom', NEW_PRESET.label, DELETE_ORIGINALS.label, MOVE_ORIGINALS.label]);
    expectSoundReferences(view);
  });

  it('stays exact through repeated insertions, reorders, removals and returns', () => {
    const entry = (value) => ({ value: String(value), label: `Entry ${value}` });
    const view = mount([CUSTOM]);
    const refreshes = [
      [5, 6], [4, 5, 6], [3, 4, 5, 6], [6, 5, 4, 3], [5, 3], [1, 2, 5, 3, 4], [6, 1, 5], [5, 1, 6, 7], [7], [2, 7, 1],
    ];
    for (const values of refreshes) {
      const entries = [CUSTOM, ...values.map(entry)];
      view.refresh(entries);
      expect(view.names()).toEqual(entries.map(({ label }) => label));
      expectSoundReferences(view);
      expectEveryOptionSelectable(view, entries);
    }
  });

  it('keeps the rows, ids and focus of options that stay', () => {
    const view = mount([CUSTOM, DELETE_ORIGINALS, MOVE_ORIGINALS]);
    const kept = view.inputOf(MOVE_ORIGINALS.label);
    const { id } = kept;
    kept.focus();
    view.refresh([NEW_PRESET, DELETE_ORIGINALS, MOVE_ORIGINALS]);
    expect(view.inputOf(MOVE_ORIGINALS.label)).toBe(kept);
    expect(kept.id).toBe(id);
    expect(view.document.activeElement).toBe(kept);
  });

  it('never gives a new option the id of a row it did not create itself', () => {
    const row = (value, label, id) => (document) => element(document, 'div', { class: 'asset-filter-multiselect-option' },
      element(document, 'label', { for: id }, element(document, 'input', { id, type: 'radio', value }), element(document, 'span', {}, label)));
    const view = mount([CUSTOM, DELETE_ORIGINALS], {
      rendered: [row('', 'Custom', 'preset-option-all'), row('1', DELETE_ORIGINALS.label, 'preset-native-option-1')],
    });
    const entries = [CUSTOM, NEW_PRESET, DELETE_ORIGINALS, MOVE_ORIGINALS];
    view.refresh(entries);
    expectSoundReferences(view);
    expectEveryOptionSelectable(view, entries);
  });

  it('holds for a searchable list, whose search follows the refreshed options', () => {
    const view = mount([CUSTOM, DELETE_ORIGINALS], { searchable: true });
    const entries = [CUSTOM, NEW_PRESET, DELETE_ORIGINALS];
    view.refresh(entries);
    expectSoundReferences(view);
    expectEveryOptionSelectable(view, entries);
    const search = view.details.querySelector('[data-cc-dropdown-search]');
    search.value = 'renamed';
    view.refresh([CUSTOM, { ...NEW_PRESET, label: 'Renamed' }, DELETE_ORIGINALS]);
    expect(view.inputs().filter((input) => !input.closest('.asset-filter-multiselect-option').hasAttribute('hidden')).map(view.labelOf)).toEqual(['Custom', 'Renamed']);
  });

  it('keeps Select all first and under its own name in a multi-select', () => {
    const view = mount([{ value: 'all', label: 'All types' }, { value: 'm', label: 'Middle' }], { mode: 'multiple', selectAll: true });
    view.refresh([{ value: 'a', label: 'First' }, { value: 'all', label: 'All types' }, { value: 'm', label: 'Middle' }]);
    expect(view.names()).toEqual(['Select all', 'First', 'Middle']);
    expectSoundReferences(view);
    view.click('First');
    expect(view.select.options.filter((option) => option.selected).map((option) => option.value)).toEqual(['a']);
    expect(view.trigger()).toBe('First');
  });

  it('accepts options inside an optgroup and keeps a disabled one unavailable', () => {
    const view = mount([CUSTOM]);
    const group = element(view.document, 'optgroup', { label: 'System' }, nativeOption(view.document, { ...NEW_PRESET, disabled: true }), nativeOption(view.document, DELETE_ORIGINALS));
    view.select.insertBefore(group, view.select.options[0]);
    syncCreatorCrateDropdownFromNative(view.select);
    expect(view.names()).toEqual([NEW_PRESET.label, DELETE_ORIGINALS.label, 'Custom']);
    expect(view.inputOf(NEW_PRESET.label).disabled).toBe(true);
    expectSoundReferences(view);
    view.click(DELETE_ORIGINALS.label);
    expect(view.select.value).toBe(DELETE_ORIGINALS.value);
  });
});

describe('option names across refreshes of a native-backed dropdown', () => {
  const renamed = { ...DELETE_ORIGINALS, label: 'Entirely New Name' };

  it('shows the new name of the chosen option in the list and on the trigger', () => {
    const view = mount([CUSTOM, DELETE_ORIGINALS, MOVE_ORIGINALS]);
    view.click(DELETE_ORIGINALS.label);
    const input = view.inputOf(DELETE_ORIGINALS.label);
    view.refresh([CUSTOM, renamed, MOVE_ORIGINALS]);

    expect(view.names()).toEqual(['Custom', renamed.label, MOVE_ORIGINALS.label]);
    expect(view.inputOf(renamed.label)).toBe(input);
    expect(view.trigger()).toBe(renamed.label);
    expect(view.summary.getAttribute('title')).toBe(renamed.label);
    expect(view.summary.getAttribute('aria-label')).toBe(`Preset filter: ${renamed.label}`);
    expectSoundReferences(view);
    expectEveryOptionSelectable(view, [CUSTOM, renamed, MOVE_ORIGINALS]);
  });

  it('leaves the trigger alone when another option was renamed, and follows a rename that moves it', () => {
    const view = mount([CUSTOM, DELETE_ORIGINALS, MOVE_ORIGINALS]);
    view.click(MOVE_ORIGINALS.label);
    const last = { ...DELETE_ORIGINALS, label: 'Zulu' };
    view.refresh([CUSTOM, MOVE_ORIGINALS, last]);
    expect(view.trigger()).toBe(MOVE_ORIGINALS.label);
    expect(view.names()).toEqual(['Custom', MOVE_ORIGINALS.label, 'Zulu']);
    expectEveryOptionSelectable(view, [CUSTOM, MOVE_ORIGINALS, last]);
  });

  it('changes only the name: suffix, thumbnail, image and disabled state stay', () => {
    const suffixed = (document) => element(document, 'div', { class: 'asset-filter-multiselect-option' }, element(document, 'label', { for: 's' }, '\n  ',
      element(document, 'input', { id: 's', type: 'radio', value: 's', 'data-cc-dropdown-option-disabled': 'true' }), '\n  ',
      element(document, 'span', {}, 'Old ', element(document, 'em', {}, '(archived)'))));
    const decorated = (document) => element(document, 'div', { class: 'asset-filter-multiselect-option' }, element(document, 'label', { for: 'w' },
      element(document, 'input', { id: 'w', type: 'radio', value: 'w' }),
      element(document, 'span', { class: 'processing-watermark-option-content' }, element(document, 'img', { src: '/image' }), element(document, 'span', {}, 'old.png'))));
    const view = mount([{ value: 's', label: 'Old' }, { value: 'w', label: 'old.png' }], { rendered: [suffixed, decorated] });
    const pictured = nativeOption(view.document, { value: 'p', label: 'Pictured' });
    writeCreatorCrateDropdownThumbnail(pictured, { state: 'unavailable' });
    view.select.append(pictured);
    syncCreatorCrateDropdownFromNative(view.select);
    expect(view.names()).toEqual(['Old (archived)', 'old.png', 'Pictured']);

    view.select.options.forEach((option) => { option.textContent = `New ${option.value}`; });
    syncCreatorCrateDropdownFromNative(view.select);
    expect(view.names()).toEqual(['New s (archived)', 'New w', 'New p']);
    expect(view.inputs().map((input) => input.disabled)).toEqual([true, false, false]);
    expect(view.details.querySelector('em').textContent).toBe('(archived)');
    expect(view.details.querySelector('img').getAttribute('src')).toBe('/image');
    expect(view.details.querySelectorAll('.cc-dropdown-option-thumbnail')).toHaveLength(1);
    expectSoundReferences(view);
  });

  it('writes a name as text', () => {
    const view = mount([CUSTOM, DELETE_ORIGINALS]);
    const markup = { ...DELETE_ORIGINALS, label: '<b>$& Name</b>' };
    view.refresh([CUSTOM, markup]);
    expect(view.names()).toEqual(['Custom', markup.label]);
    expect(view.details.querySelector('b')).toBeNull();
  });
});
