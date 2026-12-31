/**
 * What an owner reads and closes of its keyed creations that Core completes
 * (`creation_status`, `creation_list`, `creation_close`), for ordinary
 * application-graph tests: Core derives the owner itself, and the stand-in
 * owner's keys (native-authentication-double.js) are not Core's. Rows are read
 * through the ledger of tests (creation-ledger.js), in Core's shapes
 * (native/creatorcrate-native/src/creations.rs). Never evidence of Core's own
 * behavior.
 */
import { readCreationGeneration } from '../../src/data/creation-operation-repository.js';
import { createCreationOperationRepository } from './creation-ledger.js';

/**
 * Lets `ms` milliseconds pass for every creation operation of `db`: Core tells
 * the time itself, so each is made that much older.
 */
export function ageCreationOperations(db, ms) {
  const triggers = db.prepare("SELECT name, sql FROM sqlite_master WHERE type = 'trigger' AND tbl_name = 'creation_operations'").all();
  db.transaction(() => {
    for (const { name } of triggers) db.exec(`DROP TRIGGER "${name}"`);
    db.prepare(`UPDATE creation_operations SET issued_at = issued_at - @ms, admission_deadline = admission_deadline - @ms,
      accepted_at = accepted_at - @ms, resolved_at = resolved_at - @ms, updated_at = updated_at - @ms`).run({ ms });
    for (const { sql } of triggers) db.exec(sql);
  })();
}

/** What the committed receipt `row` resolves to now, as Core tells it. */
export function entityOf(db, row) {
  if (row.state !== 'committed') return null;
  const [ref] = row.resultRefs;
  // Of the disposable fixture domain (creation-fixture-domain.js).
  if (ref.kind === 'fixture_widget') {
    const widget = db.prepare(`SELECT id, title, (SELECT COUNT(*) FROM fixture_widget_parts WHERE widget_id = w.id) AS part_count
      FROM fixture_widgets w WHERE id = ? AND creation_key = ?`).get(ref.id, ref.key);
    return widget ? { state: 'available', entity: widget } : { state: 'deleted' };
  }
  if (ref.kind === 'project_asset_category') {
    const category = db.prepare(`SELECT c.id, c.project_id, c.display_name, c.directory_slug, c.enabled FROM project_asset_categories c
      JOIN project_asset_category_creation_operations o ON o.category_id = c.id WHERE c.id = ? AND o.operation_id = ?`).get(ref.id, row.operationId);
    return category ? { state: 'available', entity: { ...category, enabled: category.enabled === 1 } } : { state: 'deleted' };
  }
  if (ref.kind === 'release') {
    const release = db.prepare(`SELECT r.id, r.project_id, r.title, (SELECT COUNT(*) FROM release_assets WHERE release_id = r.id) AS asset_count
      FROM releases r JOIN release_creation_operations o ON o.release_id = r.id WHERE r.id = ? AND o.operation_id = ?`).get(ref.id, row.operationId);
    return release ? { state: 'available', entity: release } : { state: 'deleted' };
  }
  if (ref.kind === 'release_signature') {
    const id = db.prepare('SELECT signature_id FROM release_signature_creation_operations WHERE id = ? AND operation_id = ?').pluck().get(ref.id, row.operationId);
    const stored = db.prepare("SELECT value FROM app_meta WHERE key = 'releases.description_signatures'").pluck().get();
    const signature = stored && JSON.parse(stored).entries.find((entry) => entry.id === id);
    return signature ? { state: 'available', entity: signature } : { state: 'deleted' };
  }
  if (ref.kind === 'social_prep_attempt') {
    const attempt = db.prepare(`SELECT s.id AS session_id, s.release_id, s.kind, o.platforms,
        CASE WHEN s.state = 'issued' AND s.expires_at <= datetime('now') THEN 'expired' ELSE s.state END AS state
      FROM social_prep_creation_operations o JOIN social_prep_sessions s ON s.id = o.session_id WHERE o.id = ? AND o.operation_id = ?`)
      .get(ref.id, row.operationId);
    return attempt ? { state: 'available', entity: { ...attempt, platforms: attempt.platforms.split(',') } } : { state: 'deleted' };
  }
  if (row.operationType === 'settings.tag.create') {
    const tag = db.prepare(`SELECT t.id, t.display_name, t.normalized_name FROM tags t
      JOIN tag_creation_operations o ON o.tag_id = t.id WHERE t.id = ? AND o.operation_id = ?`).get(ref.id, row.operationId);
    return tag ? { state: 'available', entity: tag } : { state: 'deleted' };
  }
  if (row.operationType === 'settings.asset-category-default.create') {
    const category = db.prepare(`SELECT c.id, c.display_name, c.directory_slug, c.enabled FROM asset_category_defaults c
      JOIN asset_category_default_creation_operations o ON o.category_id = c.id WHERE c.id = ? AND o.operation_id = ?`).get(ref.id, row.operationId);
    return category ? { state: 'available', entity: { ...category, enabled: category.enabled === 1 } } : { state: 'deleted' };
  }
  if (row.operationType === 'processing.preset.create') {
    const preset = db.prepare(`SELECT p.id, p.operation_type, p.display_name FROM processing_presets p
      JOIN processing_preset_creation_operations o ON o.preset_id = p.id WHERE p.id = ? AND o.operation_id = ?`).get(ref.id, row.operationId);
    return preset ? { state: 'available', entity: preset } : { state: 'deleted' };
  }
  if (row.operationType === 'processing.preset.import') {
    const batch = db.prepare(`SELECT id, operation_type, imported_count AS imported, renamed_count AS renamed
      FROM processing_preset_import_batches WHERE id = ? AND operation_id = ?`).get(ref.id, row.operationId);
    return batch ? { state: 'available', entity: batch } : { state: 'deleted' };
  }
  if (row.operationType === 'notes.book.create') {
    const book = db.prepare(`SELECT b.id, b.title, b.sort_order, b.created_at, b.updated_at FROM books b
      JOIN book_creation_operations o ON o.book_id = b.id WHERE b.id = ? AND o.operation_id = ?`).get(ref.id, row.operationId);
    return book ? { state: 'available', entity: book } : { state: 'deleted' };
  }
  if (row.operationType === 'notes.chapter.create') {
    const chapter = db.prepare(`SELECT c.id, c.book_id, c.title, c.sort_order, c.created_at, c.updated_at FROM chapters c
      JOIN chapter_creation_operations o ON o.chapter_id = c.id WHERE c.id = ? AND o.operation_id = ?`).get(ref.id, row.operationId);
    return chapter ? { state: 'available', entity: chapter } : { state: 'deleted' };
  }
  if (row.operationType === 'notes.page.create' || row.operationType === 'notes.project-note.create') {
    const note = db.prepare(`SELECT n.id, n.book_id, n.chapter_id, n.title, n.sort_order, n.created_at, n.updated_at FROM notes n
      JOIN note_creation_operations o ON o.note_id = n.id WHERE n.id = ? AND o.operation_id = ?`).get(ref.id, row.operationId);
    return note ? { state: 'available', entity: note } : { state: 'deleted' };
  }
  const created = db.prepare('SELECT catalogue, option_value FROM project_option_creation_operations WHERE id = ? AND operation_id = ?')
    .get(ref.id, row.operationId);
  const key = created?.catalogue === 'status' ? 'project_options.status_catalogue' : 'project_options.project_type_catalogue';
  const entity = created && JSON.parse(db.prepare('SELECT value FROM app_meta WHERE key = ?').pluck().get(key))
    .entries.find(({ value }) => value === created.option_value);
  return entity ? { state: 'available', entity } : { state: 'deleted' };
}

/**
 * @param {object} deps
 * @param {() => object} deps.database
 * @param {() => number} deps.now
 */
export function createCreationLedgerDouble({ database, now }) {
  function standingOf(db, row) {
    const current = row.generation === readCreationGeneration(db);
    const expired = row.state === 'issued' && now() >= row.admissionDeadline;
    return {
      disposition: !current ? 'historical' : expired ? 'expired' : row.state,
      operation_id: row.operationId,
      state: row.state,
      current_timeline: current,
      issued_at: row.issuedAt,
      admission_deadline: row.admissionDeadline,
      accepted_at: row.acceptedAt,
      resolved_at: row.resolvedAt,
      outcome_code: row.outcomeCode,
      result: entityOf(db, row),
    };
  }

  function find(db, ownerKey, fields) {
    const row = createCreationOperationRepository(db).findOwnedOperationById({ operationId: fields.operation_id, ownerKey });
    return row && row.operationType === fields.operation_type && row.targetScope === fields.scope ? row : null;
  }

  return {
    read(type, fields, ownerKey) {
      const db = database();
      if (type === 'creation_status') {
        const row = find(db, ownerKey, fields);
        return { type, generation: readCreationGeneration(db), standing: row && standingOf(db, row) };
      }
      const ledger = createCreationOperationRepository(db);
      const scope = { ownerKey, operationType: fields.operation_type, targetScope: fields.scope, now: now() };
      const page = ledger.pageOwnerScopeOperations({
        ...scope,
        limit: fields.limit,
        after: fields.after ? { rank: fields.after.rank, issuedAt: fields.after.issued_at, operationId: fields.after.operation_id } : null,
      });
      return {
        type,
        operations: page.rows.map(({ rank, operation }) => ({ ...standingOf(db, operation), rank })),
        more: page.more,
        counts: ledger.countOwnerScopeAttention(scope),
      };
    },

    close(fields, ownerKey) {
      const db = database();
      return db.transaction(() => {
        const row = find(db, ownerKey, fields);
        const standing = row && standingOf(db, row);
        if (!standing || !['issued', 'accepted'].includes(standing.disposition)) {
          return { outcome: 'unchanged', standing, recovered: false, failure: null };
        }
        createCreationOperationRepository(db).close({ ...row, expectedState: row.state, outcomeCode: 'CLOSED_BY_OWNER', now: now() });
        return { outcome: 'closed', standing: null, recovered: false, failure: null };
      }).immediate();
    },
  };
}
