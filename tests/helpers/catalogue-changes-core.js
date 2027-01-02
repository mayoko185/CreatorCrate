/**
 * Catalogue changes of a test's database, the creation, change and deletion of
 * its projects, the renaming and movement of its assets, its projects' scans and the recovery of their directories' ownership,
 * decided and written by CreatorCrate Core itself.
 *
 * Core writes a database file, and a test's database may be private to its
 * process (`:memory:`), so each change is one job of a real worker over an
 * exact copy, and what it changed is then written to the test's database.
 * Nothing of what a change means is reimplemented here: the requests, the
 * decision and every changed row are the worker's own. A database read in
 * place (`readLive`, catalogue-core.js) is changed in place.
 *
 * The copy has no authentication owner, so what a request's own authority
 * binds is the stand-in owner's to check (native-authentication-double.js).
 */
import Database from 'better-sqlite3';
import { ASSET_CHANGE_JOB_KIND, createAssetActionClient } from '../../src/native/asset-action-client.js';
import { createAutoRenameClient } from '../../src/native/auto-rename-client.js';
import { createCatalogueChanges } from '../../src/native/catalogue-changes.js';
import { CATEGORY_CATALOGUE_JOB_KIND, createCategoryCatalogueClient } from '../../src/native/category-catalogue-client.js';
import { CATEGORY_CREATE_JOB_KIND, CATEGORY_DELETE_JOB_KIND, createCategoryDirectoryClient } from '../../src/native/category-directory-client.js';
import { KRITA_SELECTION_JOB_KIND, createKritaSelectionClient } from '../../src/native/krita-selection-client.js';
import { PROJECT_JOB_KIND, createProjectClient } from '../../src/native/project-client.js';
import { OWNERSHIP_RECOVERY_JOB_KIND } from '../../src/native/project-ownership-client.js';
import { WATERMARK_SCAN_JOB_KIND, createWatermarkScanClient } from '../../src/native/watermark-scan-client.js';
import { NOTIFICATION_SUBMIT, OBSERVATIONS, PROJECT_SCAN, SCAN_SUBMIT } from '../../src/native/worker-protocol.js';
import { asCore, catalogueReadsOf, channelOver, startCoreOver } from './catalogue-core.js';

const TERMINAL = new Set(['succeeded', 'failed', 'cancelled']);
const KINDS = new Set(['catalogue_change', PROJECT_JOB_KIND, ASSET_CHANGE_JOB_KIND, PROJECT_SCAN, WATERMARK_SCAN_JOB_KIND, OWNERSHIP_RECOVERY_JOB_KIND, CATEGORY_CATALOGUE_JOB_KIND, CATEGORY_CREATE_JOB_KIND, CATEGORY_DELETE_JOB_KIND, KRITA_SELECTION_JOB_KIND]);
// Every table a catalogue change writes, parents first; a scan writes assets too.
const TABLES = [
  'projects', 'tags', 'project_tags', 'asset_tags', 'project_primary_images', 'app_meta', 'creation_operations', 'tag_creation_operations',
  'project_option_creation_operations', 'project_page_defaults', 'project_page_default_scopes', 'project_asset_browser_preferences',
  'asset_category_defaults', 'asset_category_default_creation_operations', 'watermarks', 'watermark_scale_maps', 'processing_presets',
  'processing_preset_creation_operations', 'processing_preset_import_batches', 'processing_preset_import_batch_presets',
  'books', 'chapters', 'book_contents', 'book_creation_operations', 'chapter_creation_operations',
  'notes', 'note_projects', 'note_assets', 'note_revisions', 'note_creation_operations', 'note_deletion_snapshots',
  'project_related_note_order', 'book_page_preview_settings', 'book_page_preview_pages', 'book_primary_images',
  'releases', 'release_assets', 'release_creation_operations', 'release_signature_creation_operations',
  'social_prep_sessions', 'social_prep_session_assets', 'release_social_platforms', 'social_prep_creation_operations',
  'release_notification_occurrences', 'release_notification_deliveries', 'release_notification_channel_destinations',
  'project_directory_ownership', 'application_logs',
];
// A project's deletion takes everything that refers to it along, and its
// creation gives it categories. What Core records of the operation itself is
// left out: a test that looks at that reads Core's own database (`readLive`).
const PROJECT_TABLES = ['projects', 'project_asset_categories', 'assets', ...TABLES.filter((table) => table !== 'projects')];
// A disabled category's creation leaves its operation's result with it.
const CATEGORY_TABLES = ['project_asset_categories', ...TABLES, 'project_asset_category_creation_operations'];
// A table whose rows trade unique values: a changed one is written anew, once
// every changed one is gone.
const TRADING = new Set(['book_contents', 'project_related_note_order']);
// Of app_meta, only what a change can write: Core keeps its own values there.
const ONLY = {
  app_meta: `WHERE key LIKE 'project_options.%' OR key LIKE 'page_defaults%' OR key LIKE 'images.%' OR key LIKE 'project_ownership.%' OR key IN ('display.clock_format',
    'notes.revision_retention_count', 'nsfw_filter.enabled', 'open_locally.windows_projects_path', 'asset_browser.default_category',
    'preview.default_category', 'processing.watermark.default_id', 'releases.description_signatures', 'social_prep.enabled',
    'social_prep.platforms', 'release_notifications.settings', 'release_notifications.recent_results',
    'auto_scan.last_completed_at', 'auto_scan.next_scheduled_at')`,
};

function rowsOf(db, table, columns, key) {
  const rows = db.prepare(`SELECT ${columns.join(', ')} FROM ${table} ${ONLY[table] ?? ''}`).raw().all();
  const at = key.map((name) => columns.indexOf(name));
  return new Map(rows.map((row) => [JSON.stringify(at.map((index) => row[index])), row]));
}

/** Writes to `db` what `changed`, a copy of it since changed, holds otherwise. */
function adopt(db, changed, tables) {
  const triggers = db.prepare(`SELECT name, sql FROM sqlite_master WHERE type = 'trigger'
    AND tbl_name IN (${tables.map(() => '?').join(', ')})`).all(...tables);
  db.transaction(() => {
    // Their effects are in the copy already, and a ledger row reaches its
    // final state here in one step.
    for (const { name } of triggers) db.exec(`DROP TRIGGER "${name}"`);
    // A release keeps its project from being deleted before it.
    for (const id of db.prepare('SELECT id FROM projects').pluck().all()) {
      if (!changed.prepare('SELECT 1 FROM projects WHERE id = ?').get(id)) db.prepare('DELETE FROM releases WHERE project_id = ?').run(id);
    }
    for (const table of tables) {
      const info = db.pragma(`table_info(${table})`);
      const columns = info.map(({ name }) => name);
      const key = info.filter(({ pk }) => pk > 0).sort((a, b) => a.pk - b.pk).map(({ name }) => name);
      const before = rowsOf(db, table, columns, key);
      const after = rowsOf(changed, table, columns, key);
      const remove = db.prepare(`DELETE FROM ${table} WHERE ${key.map((name) => `${name} IS ?`).join(' AND ')}`);
      for (const [id] of before) if (!after.has(id)) remove.run(...JSON.parse(id));
      const differs = ([id, row]) => JSON.stringify(before.get(id)) !== JSON.stringify(row);
      if (TRADING.has(table)) for (const entry of after) if (before.has(entry[0]) && differs(entry)) remove.run(...JSON.parse(entry[0]));
      // Assets may have each other's paths, and too much refers to them to take
      // them away for it.
      if (table === 'assets') {
        const step = db.prepare("UPDATE assets SET relative_path = '.trading/' || id WHERE id = ?");
        for (const entry of after) if (before.has(entry[0]) && differs(entry)) step.run(...JSON.parse(entry[0]));
      }
      const rest = columns.filter((name) => !key.includes(name));
      const write = db.prepare(`INSERT INTO ${table} (${columns.join(', ')}) VALUES (${columns.map(() => '?').join(', ')})
        ON CONFLICT (${key.join(', ')}) DO ${rest.length === 0 ? 'NOTHING'
    : `UPDATE SET ${rest.map((name) => `${name} = excluded.${name}`).join(', ')}`}`);
      for (const entry of after) if (differs(entry)) write.run(...entry[1]);
    }
    for (const { sql } of triggers) db.exec(sql);
  })();
}

/**
 * Serves the catalogue change jobs of a stand-in connection against
 * `database()`, and the application's own notification operations,
 * observations and scans, one after another, as the application's write owner
 * does.
 * With `projectsRoot` it scans the projects there, and recovers them, as well. `owns(type,
 * fields)` tells whether a request is about any of these.
 */
export function createCatalogueChangeCore(database, { projectsRoot = null } = {}) {
  const jobs = new Map();
  // What a released job last told, which the application's worker still tells
  // while it retains the record.
  const released = new Map();
  let next = 1_000_000;
  let turn = Promise.resolve();

  async function submit(type, fields) {
    let done;
    const previous = turn;
    turn = new Promise((resolve) => { done = resolve; });
    await previous;
    const db = database();
    let core;
    try {
      const scans = fields.job?.kind === PROJECT_SCAN || (type === SCAN_SUBMIT && fields.operation === 'project');
      const projects = fields.job?.kind === PROJECT_JOB_KIND;
      const directories = [CATEGORY_CREATE_JOB_KIND, CATEGORY_DELETE_JOB_KIND].includes(fields.job?.kind);
      const categories = directories || fields.job?.kind === CATEGORY_CATALOGUE_JOB_KIND;
      const assets = scans || fields.job?.kind === ASSET_CHANGE_JOB_KIND;
      const looks = assets || projects || directories || [OWNERSHIP_RECOVERY_JOB_KIND, KRITA_SELECTION_JOB_KIND, WATERMARK_SCAN_JOB_KIND].includes(fields.job?.kind);
      core = await startCoreOver(db, { changing: true, projectsRoot: looks ? projectsRoot : null });
      const reply = await core.worker.jobRequest(type, fields);
      next += 1;
      jobs.set(next, { db, core, done, jobId: reply.job_id, owner: reply.owner, asked: Promise.resolve(), adopted: false, tables: projects ? PROJECT_TABLES : categories ? CATEGORY_TABLES : assets ? ['assets', ...TABLES] : TABLES });
      return { ...reply, job_id: next };
    } catch (err) {
      await core?.end();
      done();
      throw err;
    }
  }

  async function finish(id, job) {
    if (!job.adopted) {
      job.adopted = true;
      if (!job.core.inPlace) {
        const copy = new Database(job.core.file, { readonly: true });
        try {
          asCore(() => adopt(job.db, copy, job.tables));
        } finally {
          copy.close();
        }
      }
    }
  }

  return {
    owns: (type, fields) => type === NOTIFICATION_SUBMIT || type === SCAN_SUBMIT
      || (type === 'job_submit' ? KINDS.has(fields.job?.kind) : jobs.has(fields.job_id) || released.has(fields.job_id)),

    async jobRequest(type, { authority: _authority, authority_owner: _owner, ...fields }, { consume = (reply) => reply } = {}) {
      if (type === 'job_submit' || type === NOTIFICATION_SUBMIT || type === SCAN_SUBMIT || OBSERVATIONS.has(type)) return consume(await submit(type, fields));
      const id = fields.job_id;
      // As over a connection, no answer comes before the request has returned.
      await null;
      if (type === 'job_query' && released.has(id)) return consume(structuredClone(released.get(id)));
      const job = jobs.get(id);
      // The one change that writes assets; what refers to them goes with them.
      if (type === 'job_proceed' && fields.data?.includes('"operation":"remove_missing_assets"')) job.tables = ['assets', ...TABLES];
      // One request about a job after another: each is presented with its
      // owner here, and its release ends that owner and this one job's worker,
      // which the application's outlives.
      const before = job.asked;
      let answered;
      job.asked = new Promise((resolve) => { answered = resolve; });
      await before;
      if (released.has(id)) {
        answered();
        return consume(structuredClone(released.get(id)));
      }
      try {
        const reply = await job.core.worker.jobRequest(type, { ...fields, job_id: job.jobId }, { owner: job.owner });
        if (TERMINAL.has(reply.state)) await finish(id, job);
        if (type === 'job_release') {
          released.set(id, structuredClone({ ...reply, job_id: id }));
          jobs.delete(id);
          await job.core.end();
          job.done();
        }
        return consume({ ...reply, job_id: id });
      } finally {
        answered();
      }
    },
  };
}

/** The production client of projects over a real worker of `db` and the projects in `projectsRoot`. */
export function projectClientOf(db, projectsRoot) {
  const channel = channelOver(createCatalogueChangeCore(() => db, { projectsRoot }));
  return createProjectClient({ channel: () => channel });
}

/** The production scan of the Watermarks in `projectsRoot`, likewise. */
export function watermarkScansOf(db, projectsRoot) {
  const channel = channelOver(createCatalogueChangeCore(() => db, { projectsRoot }));
  return createWatermarkScanClient({ channel: () => channel });
}

/** The production client of asset actions, likewise. */
export function assetActionClientOf(db, projectsRoot, options) {
  return assetActionsOf(db, projectsRoot, options).client;
}

/** That client with the job channel it is over: `{ client, channel }`. */
export function assetActionsOf(db, projectsRoot) {
  const channel = channelOver(createCatalogueChangeCore(() => db, { projectsRoot }));
  const client = createAssetActionClient({
    changes: createCatalogueChanges({ channel: () => channel }), channel: () => channel,
  });
  return { client, channel };
}

/** The production client of the selection of Krita documents, likewise, which has the codec adapter of this tree read them. */
export function kritaSelectionsOf(db, projectsRoot = null) {
  const channel = channelOver(createCatalogueChangeCore(() => db, { projectsRoot }));
  return createKritaSelectionClient({ channel: () => channel });
}

/** The production client of Auto Rename, likewise. */
export function autoRenameClientOf(db, projectsRoot, options) {
  return createAutoRenameClient({ actions: assetActionClientOf(db, projectsRoot, options), reads: catalogueReadsOf(db).assets });
}

/** The production client of catalogue changes over a real worker of `db`, for tests of what composes it. */
export function catalogueChangesOf(db) {
  const channel = channelOver(createCatalogueChangeCore(() => db));
  return createCatalogueChanges({ channel: () => channel });
}

/** The production client of the category changes that concern the database alone, likewise. */
export function categoryCatalogueOf(db) {
  const channel = channelOver(createCatalogueChangeCore(() => db));
  return createCategoryCatalogueClient({ channel: () => channel });
}

/** The production client of what creates or deletes a category's directory, over the projects in `projectsRoot`, likewise. */
export function categoryDirectoriesOf(db, projectsRoot) {
  const channel = channelOver(createCatalogueChangeCore(() => db, { projectsRoot }));
  return createCategoryDirectoryClient({ channel: () => channel });
}
