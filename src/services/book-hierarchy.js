/**
 * The order of everything in a Book as a page submits it: what it was made
 * from (`expected`) and what it is to be (`target`). Only its form is checked
 * here. CreatorCrate Core compares it with what the Book holds and writes it
 * (native/creatorcrate-native/src/persistence/notes.rs, `reorder_hierarchy`).
 */
import { BookValidationError } from './book-service.js';

export class BookHierarchyValidationError extends BookValidationError {
  constructor(message = 'The Book hierarchy is invalid.', { code = 'HIERARCHY_INVALID', status = 400 } = {}) {
    super({ hierarchy: message });
    this.name = 'BookHierarchyValidationError';
    this.code = code;
    this.status = status;
  }
}

const isId = (value) => Number.isSafeInteger(value) && value > 0;
const isObject = (value) => value !== null && typeof value === 'object'
  && (Object.getPrototypeOf(value) === Object.prototype || Object.getPrototypeOf(value) === null);

function invalid(message) {
  throw new BookHierarchyValidationError(message);
}

function exactKeys(value, keys, label) {
  if (!isObject(value) || Object.keys(value).length !== keys.length
    || !keys.every((key) => Object.hasOwn(value, key))) {
    invalid(`${label} must contain only ${keys.join(', ')}.`);
  }
}

function hierarchyShape(value, label) {
  if (!Array.isArray(value)) invalid(`${label} must be an array.`);
  const chapters = new Set();
  const pages = new Set();
  function pageId(id) {
    if (!isId(id)) invalid(`${label} Page IDs must be positive safe integers.`);
    if (pages.has(id)) invalid(`${label} contains duplicate Page ${id}.`);
    pages.add(id);
    return id;
  }
  // Copy without sorting, coercing, deduplicating, or retaining caller references.
  return Array.from(value, (node) => {
    if (!isObject(node) || !['chapter', 'page'].includes(node.type)) {
      invalid(`${label} nodes must be Chapters or Pages.`);
    }
    if (node.type === 'page') {
      exactKeys(node, ['type', 'id'], `${label} root Page`);
      return { type: 'page', id: pageId(node.id) };
    }
    exactKeys(node, ['type', 'id', 'pages'], `${label} Chapter`);
    if (!isId(node.id)) invalid(`${label} Chapter IDs must be positive safe integers.`);
    if (chapters.has(node.id)) invalid(`${label} contains duplicate Chapter ${node.id}.`);
    chapters.add(node.id);
    if (!Array.isArray(node.pages)) invalid(`${label} Chapter pages must be an array of Page IDs.`);
    return { type: 'chapter', id: node.id, pages: Array.from(node.pages, pageId) };
  });
}

/** `{ version, expected, target }`, a copy of `value` in exactly that form. */
export function assertBookHierarchySubmission(value) {
  exactKeys(value, ['version', 'expected', 'target'], 'Hierarchy payload');
  if (value.version !== 1) invalid('Hierarchy payload version must be 1.');
  return {
    version: 1,
    expected: hierarchyShape(value.expected, 'expected'),
    target: hierarchyShape(value.target, 'target'),
  };
}

/** Parse the one JSON string of the `hierarchy` field. */
export function parseBookHierarchyPayload(value) {
  if (typeof value !== 'string') invalid('Hierarchy must be a single JSON string.');
  let parsed;
  try {
    parsed = JSON.parse(value);
  } catch {
    invalid('Hierarchy must contain valid JSON.');
  }
  return assertBookHierarchySubmission(parsed);
}
