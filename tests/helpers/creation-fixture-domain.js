// ID-02 — disposable test domain for creation orchestration. A shelf (scope)
// owns widgets (parent entity) and widget parts (related rows). Widget ids
// deliberately use a reusable INTEGER PRIMARY KEY (no AUTOINCREMENT) so a
// deleted id is reallocated, and each widget stores the creating operation id
// as its stable identity discriminator (result ref `key`).
//
// Never used by production wiring: tests install the schema into disposable
// databases, register the adapter through isolated app construction and deliver
// to `createWidgetCore`, which stands in for Core (creation-core-double.js).
import { CreationInputError, defineCreationAdapter } from '../../src/services/creation-operation-orchestrator.js';
import { createCreationCoreDouble, FixtureRefusal } from './creation-core-double.js';

export const WIDGET_TYPE = 'fixture.widget.create';
export const GADGET_TYPE = 'fixture.gadget.create';
export const shelfScope = (id) => `fixture-shelf:${id}`;

export function installFixtureSchema(db) {
  db.exec(`
    CREATE TABLE IF NOT EXISTS fixture_shelves (
      id INTEGER PRIMARY KEY, title TEXT NOT NULL, archived INTEGER NOT NULL DEFAULT 0);
    CREATE TABLE IF NOT EXISTS fixture_widgets (
      id INTEGER PRIMARY KEY,
      shelf_id INTEGER NOT NULL REFERENCES fixture_shelves(id),
      title TEXT NOT NULL,
      creation_key TEXT NOT NULL UNIQUE);
    CREATE TABLE IF NOT EXISTS fixture_widget_parts (
      id INTEGER PRIMARY KEY,
      widget_id INTEGER NOT NULL REFERENCES fixture_widgets(id) ON DELETE CASCADE,
      position INTEGER NOT NULL,
      label TEXT NOT NULL);
  `);
}

export function addShelf(db, id, { archived = false } = {}) {
  db.prepare('INSERT INTO fixture_shelves (id, title, archived) VALUES (?, ?, ?)').run(id, `Shelf ${id}`, archived ? 1 : 0);
}

export function counts(db) {
  return {
    widgets: db.prepare('SELECT COUNT(*) FROM fixture_widgets').pluck().get(),
    parts: db.prepare('SELECT COUNT(*) FROM fixture_widget_parts').pluck().get(),
  };
}

function parseShelfScope(raw) {
  return typeof raw === 'string' && /^fixture-shelf:[1-9][0-9]{0,8}$/.test(raw) ? raw : null;
}

const shelfIdOf = (scope) => Number(scope.slice('fixture-shelf:'.length));

/**
 * The adapter of widgets, with `overrides` of its hooks.
 */
export function createWidgetAdapter(overrides = {}) {
  return defineCreationAdapter({
    operationType: WIDGET_TYPE,
    keyEnforcement: 'optional',
    refusalCodes: ['WIDGET_PART_REFUSED', 'WIDGET_SHELF_UNAVAILABLE'],
    parseScope: parseShelfScope,
    authorizeScope: ({ scope }) => parseShelfScope(scope) !== null,
    canonicalize(input) {
      if (!input || typeof input !== 'object' || Array.isArray(input)) throw new CreationInputError();
      const { title } = input;
      let parts = input.parts ?? [];
      if (typeof parts === 'string') parts = [parts];
      if (typeof title !== 'string' || !Array.isArray(parts) || parts.length > 10 || parts.some((p) => typeof p !== 'string')) {
        throw new CreationInputError('Widget input is malformed.', { fields: { title: 'A title is required.' } });
      }
      return { intent: { title, parts }, fingerprintFields: [['title', title], ['parts', { list: parts }]] };
    },
    presentNativeResult: ({ entity }) => ({ widgetId: entity.id, title: entity.title, partCount: entity.part_count }),
    resultLocation: (result) => `/fixture/widgets/${result.widgetId}`,
    describeRefusal: (code) => ({
      message: code === 'WIDGET_PART_REFUSED' ? 'One of the parts was refused.' : 'The shelf is not available.',
    }),
    ...overrides,
  });
}

/**
 * The stand-in of Core for widgets: `deliver` is what a fixture route delivers
 * to.
 * @param {object} [hooks] - `failures: { remaining }`: a transient error of the
 *   completion while above 0
 */
export function createWidgetCore({ database, now, hooks = {} }) {
  return createCreationCoreDouble({
    database,
    now,
    create({ db, intent, scope, operationId }) {
      const shelf = db.prepare('SELECT archived FROM fixture_shelves WHERE id = ?').get(shelfIdOf(scope));
      if (!shelf || shelf.archived) throw new FixtureRefusal('WIDGET_SHELF_UNAVAILABLE', { shelf: 'The shelf is archived.' });
      const widgetId = Number(db.prepare('INSERT INTO fixture_widgets (shelf_id, title, creation_key) VALUES (?, ?, ?)')
        .run(shelfIdOf(scope), intent.title, operationId).lastInsertRowid);
      intent.parts.forEach((label, position) => {
        if (label === 'REFUSE') {
          throw new FixtureRefusal('WIDGET_PART_REFUSED', { [`parts[${position}]`]: `Part "${label}" is not allowed.` });
        }
        if (label === 'FAIL' || hooks.failures?.remaining > 0) {
          if (hooks.failures) hooks.failures.remaining -= 1;
          throw new Error('Simulated transient domain failure');
        }
        db.prepare('INSERT INTO fixture_widget_parts (widget_id, position, label) VALUES (?, ?, ?)').run(widgetId, position, label);
      });
      return [{ kind: 'fixture_widget', id: widgetId, key: operationId }];
    },
  });
}
