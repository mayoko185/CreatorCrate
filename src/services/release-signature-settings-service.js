import { CatalogueChangeRefusal } from '../native/catalogue-changes.js';

export const RELEASE_SIGNATURES_KEY = 'releases.description_signatures';
const VERSION = 1;
const NAME_MAX = 100;
const BODY_MAX = 4000;
const ID_PATTERN = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

export class ReleaseSignatureValidationError extends Error {
  constructor(errors) {
    super('Release signature validation failed');
    this.errors = errors;
    this.status = 422;
  }
}

export class ReleaseSignatureIntegrityError extends Error {
  constructor(cause) {
    super('Stored release signatures are invalid.', { cause });
  }
}

/** The signatures are changed, but cannot be shown. */
export class ReleaseSignaturesUnshownError extends Error {
  constructor(cause) {
    super('The signatures were changed, but cannot be shown right now. Reload the page before changing them again.', { cause });
    this.name = 'ReleaseSignaturesUnshownError';
    this.status = 503;
    this.expose = true;
  }
}

function invalid(errors) {
  throw new ReleaseSignatureValidationError(errors);
}

function isObject(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function hasKeys(value, keys) {
  return isObject(value) && Object.keys(value).length === keys.length
    && keys.every((key) => Object.hasOwn(value, key));
}

function validateDocument(document) {
  if (!hasKeys(document, ['version', 'entries', 'defaultId'])
    || document.version !== VERSION || !Array.isArray(document.entries)
    || (document.defaultId !== null && typeof document.defaultId !== 'string')) {
    invalid({ document: 'Invalid release signature document.' });
  }
  const ids = new Set();
  for (const entry of document.entries) {
    if (!hasKeys(entry, ['id', 'name', 'body']) || typeof entry.id !== 'string'
      || !ID_PATTERN.test(entry.id) || ids.has(entry.id)
      || typeof entry.name !== 'string' || entry.name.trim() !== entry.name
      || entry.name.length < 1 || entry.name.length > NAME_MAX
      || typeof entry.body !== 'string' || entry.body.length > BODY_MAX) {
      invalid({ document: 'Invalid release signature entry.' });
    }
    ids.add(entry.id);
  }
  if (document.defaultId !== null && !ids.has(document.defaultId)) {
    invalid({ defaultId: 'Default signature must exist in the catalogue.' });
  }
  return document;
}

/**
 * The validated catalogue held by a stored app_meta value (`undefined`: none
 * stored yet, the empty catalogue).
 */
export function parseReleaseSignatureDocument(stored) {
  if (stored === undefined) return { version: VERSION, entries: [], defaultId: null };
  try {
    const document = validateDocument(JSON.parse(stored));
    return { ...document, entries: document.entries.map((entry) => ({ ...entry })) };
  } catch (cause) {
    throw new ReleaseSignatureIntegrityError(cause);
  }
}

/**
 * The release signatures: the settings the request was given tell them, and
 * CreatorCrate Core changes them, each change decided against the stored
 * document in its own transaction. A stored document that is itself invalid is
 * neither shown nor overwritten.
 *
 * @param {object} deps
 * @param {{ getValue: Function, refresh: Function }} deps.settings - the stored settings
 * @param {object} deps.changes - src/native/catalogue-changes.js
 */
export function createReleaseSignatureSettingsService({ settings, changes } = {}) {
  if (typeof settings?.getValue !== 'function' || typeof changes?.changeSignatures !== 'function') {
    throw new TypeError('Release signature settings require the settings and the catalogue changes.');
  }

  const read = () => parseReleaseSignatureDocument(settings.getValue(RELEASE_SIGNATURES_KEY));

  // The whole catalogue as a change that was made left it.
  function changed() {
    try {
      return read();
    } catch (error) {
      throw new ReleaseSignaturesUnshownError(error);
    }
  }

  async function change(what, members) {
    try {
      await changes.changeSignatures(what, members);
    } catch (error) {
      if (error instanceof CatalogueChangeRefusal && error.fields) invalid(error.fields);
      throw error;
    }
    await settings.refresh();
    return changed();
  }

  // Exactly a name and a body; what of them is accepted is Core's to say, of
  // any other value as of an empty name and a body too long.
  function submitted(input) {
    if (!hasKeys(input, ['name', 'body'])) invalid({ signature: 'Name and body are required.' });
    return {
      name: typeof input.name === 'string' ? input.name : '',
      body: typeof input.body === 'string' ? input.body : ' '.repeat(BODY_MAX + 1),
    };
  }

  const named = (id) => (typeof id === 'string' ? id : '');

  return {
    getConfiguration: read,
    /** Reads the signatures again after a change of theirs that was not made here, which `getChangedConfiguration` then tells. */
    refresh: () => settings.refresh(),
    getChangedConfiguration: changed,
    add: async (input) => change('add', submitted(input)),
    async edit(id, input) {
      if (typeof id !== 'string' || !ID_PATTERN.test(id)) invalid({ id: 'Invalid signature ID.' });
      return change('edit', { signature: id, ...submitted(input) });
    },
    delete: async (id) => change('delete', { signature: named(id) }),
    async reorder(orderedIds) {
      if (!Array.isArray(orderedIds) || orderedIds.some((id) => typeof id !== 'string')) {
        invalid({ orderedIds: 'Order must contain unique signature IDs.' });
      }
      return change('reorder', { signatures: orderedIds });
    },
    setDefault: async (id) => change('choose', { signature: id === null ? null : named(id) }),
  };
}
