/**
 * Release and Social Preparation rows as fixtures: a test's starting state,
 * what it changes behind a page's back, or what it finds stored. In the
 * application CreatorCrate Core makes these changes and reads; its behavior is
 * never what a test using these checks (tests/helpers/catalogue-core.js and
 * catalogue-changes-core.js run the real one).
 */
import { randomUUID } from 'node:crypto';

/** A time as the database writes it: UTC, to the second. */
export const storedTime = (date = new Date()) => date.toISOString().slice(0, 19).replace('T', ' ');

/** The release signatures stored in `db`, as `{ version, entries, defaultId }`; each change gives them as they are then. */
export function signatureRecords(db) {
  const read = () => {
    const stored = db.prepare("SELECT value FROM app_meta WHERE key = 'releases.description_signatures'").pluck().get();
    return stored === undefined ? { version: 1, entries: [], defaultId: null } : JSON.parse(stored);
  };
  const write = (document) => {
    db.prepare(`INSERT INTO app_meta (key, value) VALUES ('releases.description_signatures', ?)
      ON CONFLICT (key) DO UPDATE SET value = excluded.value`).run(JSON.stringify(document));
    return document;
  };
  return {
    getConfiguration: read,
    add({ name, body }) {
      const document = read();
      return write({ ...document, entries: [...document.entries, { id: randomUUID(), name, body }] });
    },
    reorder(ids) {
      const document = read();
      return write({ ...document, entries: ids.map((id) => document.entries.find((entry) => entry.id === id)) });
    },
    setDefault: (id) => write({ ...read(), defaultId: id }),
  };
}

export function releaseRecords(db) {
  const records = {
    /** A release, with its project's status, or undefined. */
    findById: (id) => db.prepare('SELECT r.*, p.status AS project_status FROM releases r JOIN projects p ON p.id = r.project_id WHERE r.id = ?').get(id),
    findByProjectId: (projectId) => db.prepare('SELECT * FROM releases WHERE project_id = ? ORDER BY id').all(projectId),
    titled: (title) => db.prepare('SELECT * FROM releases WHERE title = ?').get(title),

    /** A release of `projectId` (or of `{ projectId, ... }`), with `platforms` chosen and `assetIds` in their order. */
    create(projectId, fields, selected) {
      if (typeof projectId === 'object') return records.create(projectId.projectId, projectId);
      const {
        title = 'Release', description = '', notes = '', plannedDate = null, plannedTime = null, publishedDate = null, patreonUrl = null,
        platforms = [], assetIds = selected ?? [],
      } = fields ?? {};
      const release = db.prepare(`INSERT INTO releases (project_id, title, description, notes, planned_date, planned_time, published_date, patreon_url)
        VALUES (?, ?, ?, ?, ?, ?, ?, ?) RETURNING *`).get(
        projectId, title, description, notes, plannedDate, plannedDate ? plannedTime : null, publishedDate, patreonUrl,
      );
      records.choosePlatforms(release.id, platforms);
      assetIds.forEach((assetId, index) => records.addAsset(release.id, assetId, 'attachment', index));
      return release;
    },
    /** With `selections` (`{ assetId, role, sortOrder }`). */
    createWithAssetSelections(input, selections) {
      const release = records.create(input);
      for (const { assetId, role, sortOrder } of selections) records.addAsset(release.id, assetId, role, sortOrder);
      return release;
    },

    /** Changes the named columns of a release: `{ title, planned_date, ... }`. */
    update(id, columns) {
      const names = Object.keys(columns);
      db.prepare(`UPDATE releases SET ${names.map((name) => `${name} = ?`).join(', ')} WHERE id = ?`).run(...Object.values(columns), id);
      return records.findById(id);
    },
    /** Changes what `input`, as the edit form names it, has of a release. */
    save(id, input) {
      const columns = Object.entries({
        title: input.title, description: input.description, notes: input.notes, planned_date: input.plannedDate,
        planned_time: input.plannedTime, published_date: input.publishedDate, patreon_url: input.patreonUrl,
      }).filter(([, value]) => value !== undefined).map(([name, value]) => [name, /_(date|time|url)$/.test(name) ? value || null : value]);
      if (input.selectedPlatforms) records.choosePlatforms(id, input.selectedPlatforms);
      return columns.length > 0 ? records.update(id, Object.fromEntries(columns)) : records.findById(id);
    },
    publish: (id, date) => records.update(id, { published_date: date }),
    archive: (id) => records.update(id, { archived_at: storedTime() }),
    delete: (id) => db.prepare('DELETE FROM releases WHERE id = ?').run(id).changes > 0,

    /** The assets of a release in its order, each with its record. */
    assets: (id) => db.prepare(`SELECT ra.*, a.project_id, a.category_id, a.relative_path, a.nested_path, a.filename, a.extension, a.mime_type, a.size_bytes,
        a.modified_at, a.source_animated, a.source_generation, a.is_present, a.last_seen_at, a.missing_since
      FROM release_assets ra JOIN assets a ON a.id = ra.asset_id WHERE ra.release_id = ? ORDER BY ra.sort_order, ra.asset_id`).all(id),
    listReleaseAssets: (id) => records.assets(id),
    addReleaseAsset: (id, assetId, role, sortOrder) => records.addAsset(id, assetId, role, sortOrder),
    addAsset(id, assetId, role = 'attachment', sortOrder = 0) {
      return db.prepare('INSERT INTO release_assets (release_id, asset_id, role, sort_order) VALUES (?, ?, ?, ?) RETURNING *')
        .get(id, assetId, role, sortOrder);
    },
    removeAsset: (id, assetId) => db.prepare('DELETE FROM release_assets WHERE release_id = ? AND asset_id = ?').run(id, assetId).changes > 0,

    /** Has the release be for exactly `platforms`; what they have prepared stays. */
    choosePlatforms(id, platforms) {
      db.prepare('UPDATE release_social_platforms SET is_selected = 0 WHERE release_id = ?').run(id);
      for (const platform of platforms) {
        db.prepare(`INSERT INTO release_social_platforms (release_id, platform) VALUES (?, ?)
          ON CONFLICT (release_id, platform) DO UPDATE SET is_selected = 1`).run(id, platform);
      }
    },
    platforms: (id) => db.prepare('SELECT * FROM release_social_platforms WHERE release_id = ? ORDER BY platform').all(id),
    platform: (id, platform) => records.platforms(id).find((row) => row.platform === platform),
    /** Changes the named columns of where a platform stands. */
    setPlatform(id, platform, columns) {
      const names = Object.keys(columns);
      db.prepare(`UPDATE release_social_platforms SET ${names.map((name) => `${name} = ?`).join(', ')} WHERE release_id = ? AND platform = ?`)
        .run(...Object.values(columns), id, platform);
      return records.platform(id, platform);
    },

    /** Stores whether posts are prepared and for which platforms; what is undefined stays. */
    savePreparation({ enabled, platforms }) {
      const store = db.prepare('INSERT INTO app_meta (key, value) VALUES (?, ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value');
      if (enabled !== undefined) store.run('social_prep.enabled', enabled ? '1' : '0');
      if (platforms !== undefined) store.run('social_prep.platforms', platforms.join(','));
    },

    session: (id) => db.prepare('SELECT * FROM social_prep_sessions WHERE id = ?').get(id),
    sessions: (releaseId) => db.prepare('SELECT * FROM social_prep_sessions WHERE release_id = ? ORDER BY rowid').all(releaseId),
    /** A session of a release with the named columns, which has `platforms` and the release's assets as they are. */
    createSession(releaseId, { platforms = [], ...columns } = {}) {
      const row = {
        id: randomUUID(), release_id: releaseId, kind: 'initial', state: 'issued', intent_hash: null,
        expires_at: storedTime(new Date(Date.now() + 15 * 60_000)), ...columns,
      };
      const names = Object.keys(row);
      db.prepare(`INSERT INTO social_prep_sessions (${names.join(', ')}) VALUES (${names.map(() => '?').join(', ')})`).run(...Object.values(row));
      db.prepare(`INSERT INTO social_prep_session_assets (session_id, asset_id, project_id, role, sort_order, relative_path, nested_path, filename,
          extension, mime_type, size_bytes, is_present)
        SELECT ?, a.id, a.project_id, ra.role, ra.sort_order, a.relative_path, a.nested_path, a.filename, a.extension, a.mime_type, a.size_bytes, a.is_present
        FROM release_assets ra JOIN assets a ON a.id = ra.asset_id WHERE ra.release_id = ?`).run(row.id, releaseId);
      for (const platform of platforms) records.setPlatform(releaseId, platform, { session_id: row.id });
      return records.session(row.id);
    },
    updateSession(id, columns) {
      const names = Object.keys(columns);
      db.prepare(`UPDATE social_prep_sessions SET ${names.map((name) => `${name} = ?`).join(', ')} WHERE id = ?`).run(...Object.values(columns), id);
      return records.session(id);
    },
    sessionAssets: (id) => db.prepare('SELECT * FROM social_prep_session_assets WHERE session_id = ? ORDER BY sort_order, asset_id').all(id),
  };
  return records;
}
