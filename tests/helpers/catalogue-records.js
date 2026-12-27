/**
 * Tag, tag assignment, Project option and archive rows as fixtures: a test's
 * starting state, or what it finds stored. In the application CreatorCrate
 * Core makes these changes; its behavior is never what a test using these
 * checks (tests/helpers/catalogue-changes-core.js runs the real one).
 */
import slugify from '@sindresorhus/slugify';

const TAG = 't.id, t.display_name, t.normalized_name, t.created_at, t.updated_at';
const ORDER = 'ORDER BY t.display_name COLLATE NOCASE ASC, t.normalized_name ASC, t.id ASC';
const CATALOGUE_KEYS = {
  status: 'project_options.status_catalogue',
  projectType: 'project_options.project_type_catalogue',
};

/** Archives an active project's record; its files are untouched, as they are in the application. */
export function archiveProjectRecord(db, id) {
  return db.prepare(`UPDATE projects SET status = 'archived', archived_at = datetime('now'), updated_at = datetime('now')
    WHERE id = ? AND archived_at IS NULL RETURNING *`).get(id);
}

export function catalogueRecords(db) {
  const owner = { project: ['project_tags', 'project_id'], asset: ['asset_tags', 'asset_id'] };
  const assign = ([table, column], id, tagId) => db.prepare(
    `INSERT INTO ${table} (${column}, tag_id) VALUES (?, ?) ON CONFLICT DO NOTHING`,
  ).run(id, tagId).changes > 0;
  const assigned = ([table, column], id) => db.prepare(
    `SELECT ${TAG} FROM tags t JOIN ${table} a ON a.tag_id = t.id WHERE a.${column} = ? ${ORDER}`,
  ).all(id);
  const replace = ([table, column], id, tagIds) => db.transaction(() => {
    for (const { id: tagId } of assigned([table, column], id)) {
      if (!tagIds.includes(tagId)) db.prepare(`DELETE FROM ${table} WHERE ${column} = ? AND tag_id = ?`).run(id, tagId);
    }
    for (const tagId of tagIds) assign([table, column], id, tagId);
    return assigned([table, column], id);
  })();

  const entriesOf = (kind) => JSON.parse(
    db.prepare('SELECT value FROM app_meta WHERE key = ?').pluck().get(CATALOGUE_KEYS[kind]),
  ).entries;
  const store = (kind, entries) => db.prepare('UPDATE app_meta SET value = ? WHERE key = ?')
    .run(JSON.stringify({ version: 1, entries }), CATALOGUE_KEYS[kind]);

  return {
    create: ({ displayName, normalizedName }) => db.prepare(`INSERT INTO tags (display_name, normalized_name) VALUES (?, ?)
      RETURNING id, display_name, normalized_name, created_at, updated_at`).get(displayName, normalizedName),
    createTag({ name }) {
      return this.create({ displayName: name.trim(), normalizedName: name.trim().toLowerCase() });
    },
    findById: (id) => db.prepare(`SELECT ${TAG} FROM tags t WHERE t.id = ?`).get(id),
    list: () => db.prepare(`SELECT ${TAG} FROM tags t ${ORDER}`).all(),
    deleteTag: (id) => db.prepare('DELETE FROM tags WHERE id = ?').run(id).changes > 0,

    assignToProject: (projectId, tagId) => assign(owner.project, projectId, tagId),
    removeFromProject: (projectId, tagId) => db.prepare('DELETE FROM project_tags WHERE project_id = ? AND tag_id = ?')
      .run(projectId, tagId).changes > 0,
    listProjectTags: (projectId) => assigned(owner.project, projectId),
    replaceProjectTags: (projectId, tagIds) => replace(owner.project, projectId, tagIds),
    assignToAsset: (assetId, tagId) => assign(owner.asset, assetId, tagId),
    listAssetTags: (assetId) => assigned(owner.asset, assetId),
    replaceAssetTags: (assetId, tagIds) => replace(owner.asset, assetId, tagIds),

    getStatusCatalogue: () => entriesOf('status'),
    getProjectTypeCatalogue: () => entriesOf('projectType'),
    addOption(kind, { name, color }) {
      const entry = { value: slugify(name.trim(), { lowercase: true }), label: name.trim(), color: color.toUpperCase() };
      store(kind, [...entriesOf(kind), entry]);
      return entry;
    },
    updateOptionColor(kind, { value, color }) {
      store(kind, entriesOf(kind).map((entry) => (entry.value === value ? { ...entry, color: color.toUpperCase() } : entry)));
    },
    reorderOptions(kind, values) {
      const entries = entriesOf(kind);
      store(kind, values.map((value) => entries.find((entry) => entry.value === value)));
    },
    /** An option nothing uses. */
    deleteOption: (kind, value) => store(kind, entriesOf(kind).filter((entry) => entry.value !== value)),

    /** The blur filter as Settings stores it. */
    setNsfwFilter: (enabled) => db.prepare(`INSERT INTO app_meta (key, value) VALUES ('nsfw_filter.enabled', ?)
      ON CONFLICT(key) DO UPDATE SET value = excluded.value`).run(enabled ? '1' : '0'),

    archiveProject: (id) => archiveProjectRecord(db, id),
  };
}
