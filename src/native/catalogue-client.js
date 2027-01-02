/**
 * The application catalogue as its pages read it: projects, project assets,
 * the asset library, the releases with their asset management, the Dashboard and
 * the Calendar, the asset pickers, tags,
 * the Project option catalogues, the settings, the application's log and its export, the processing configuration
 * (presets, scale maps and the Watermark catalogue), the Books of the
 * Notes with what they hold, preview and have as covers, their Pages, and
 * whole Books for an export. A thin client of CreatorCrate Core, which alone
 * reads the database for them
 * (native/creatorcrate-native/src/catalogue.rs); there is no other
 * implementation to fall back to.
 *
 * Each method is one read, so everything it resolves with is one snapshot of
 * the database, however long its delivery took. Its records arrive page by
 * page (`readPaged` in job-delivery.js) and become rows as they arrive: no
 * page is held once its records were taken. A record is `[kind, ...values]`,
 * its values by position as `persistence/browsing.rs`, `tagging.rs`,
 * `options.rs`, `settings.rs`, `presets.rs`, `watermarks.rs`, `books.rs`,
 * `previews.rs`, `covers.rs`, `primary_images.rs`, `notes.rs`, `notes/undo.rs`,
 * `releases/browse.rs`, `transfer/export.rs`, `logs.rs` and `logs/export.rs` select them; the column lists below name them and must
 * follow them.
 *
 * What a read shows decides nothing. A write that depends on it checks it
 * again in its own transaction.
 */
import {
  AssetPickerCursorError,
  decodeAssetPickerCursor,
  encodeAssetPickerCursor,
  normalizeAssetPickerLimit,
  normalizeAssetPickerQuery,
} from '../data/asset-picker-pagination.js';
import { nativeJobChannel } from './job-delivery.js';
import { refusesAuthority } from './request-authority.js';
import { OWNERSHIP_READ } from './worker-protocol.js';

// The kinds of record (`tag` of the persistence modules named above).
const KIND = Object.freeze({
  HEAD: 1,
  PROJECT: 2,
  CATEGORY: 3,
  EXTENSION: 4,
  TAG: 5,
  ASSET: 6,
  ASSET_TAG: 7,
  ASSET_RELEASE: 8,
  SLIDE: 9,
  NAVIGATION: 10,
  PROJECT_TAG: 11,
  SUMMARY: 12,
  PRIMARY: 13,
  SUMMARY_TAG: 14,
  STATUS: 15,
  OPTION: 16,
  RELEASE: 17,
  MEMBER: 18,
  AGGREGATE: 19,
  HYDRATED: 20,
  OWNER: 21,
  OWNERSHIP: 177,
  ARTIFACT: 178,
  PUBLISHED: 179,
  SUBJECT: 30,
  TAG_OF_PROJECT: 31,
  TAG_OF_ASSET: 32,
  CATALOGUE: 40,
  CATALOGUE_OPTION: 41,
  SETTING: 50,
  PROJECT_VALUE: 51,
  PROJECT_SCOPE: 52,
  PREFERENCE: 53,
  DEFAULT_CATEGORY: 54,
  PIECE: 55,
  PRESET: 60,
  CREATED_PRESETS: 61,
  SCALE_MAP: 65,
  WATERMARK: 66,
  DEFAULT_WATERMARK: 67,
  BOOK: 70,
  CHAPTER: 71,
  PAGE: 72,
  ENTRY: 73,
  UNPLACED: 74,
  PAGE_TEXT: 75,
  COVER: 76,
  PREVIEW: 77,
  PREVIEW_PAGE: 78,
  NOTE: 80,
  NOTE_PROJECT: 81,
  NOTE_ASSET: 82,
  FOUND: 83,
  REVISION: 84,
  REVISION_TEXT: 85,
  PLACE: 86,
  DAMAGE: 87,
  DELETION: 88,
  CREATED_BY: 89,
  LINKED: 90,
  RELEASE_PLATFORM: 132,
  RELEASE_ACTION: 139,
  LISTED_RELEASE: 150,
  ACTIVE_RELEASE: 151,
  RELEASE_ASSET: 152,
  RELEASE_TOTALS: 153,
  DAY: 154,
  OPEN_DAY: 155,
  NEXT_RELEASE: 156,
  RELEASE_COVER: 157,
  RELEASE_TARGET: 158,
  ASSET_STATE: 159,
  NOTIFICATION_SETTINGS: 170,
  NOTIFICATION_RESULT: 171,
  NOTIFICATION_EXAMPLE: 172,
  LOG_PAGE: 22,
  LOG_RECORD: 23,
  LOG_CHOICE: 24,
  LOG_EXPORT: 25,
  LOG_EXPORT_CHUNK: 26,
  LOG_EXPORT_REFUSED: 27,
});

// Those of an export (persistence/transfer/export.rs, `tag`).
const EXPORTED = Object.freeze({
  EXISTING: 100,
  BOOK: 101,
  CHAPTER: 102,
  ENTRY: 103,
  PAGE: 104,
  REVISION: 105,
  PROJECT: 106,
  ASSET: 107,
  GONE: 108,
  PREVIEW: 109,
  CHOSEN: 110,
  COVER: 111,
  DAMAGE: 112,
});

const PROJECT = [
  'id', 'title', 'slug', 'description', 'notes', 'status', 'project_type', 'patreon_url', 'created_at', 'updated_at',
  'archived_at', 'project_dir',
];
const CATEGORY = ['id', 'display_name', 'directory_slug', 'display_order', 'enabled'];
const DEFAULT_CATEGORY = ['id', 'display_name', 'display_order', 'enabled', 'created_at', 'updated_at', 'directory_slug'];
const TAG = ['id', 'display_name', 'normalized_name'];
const LOG_OPTIONS = ['level', 'kind', 'subsystem', 'time', 'pageSize', 'timezone', 'autoRefresh'];
const LOG_RECORD = [
  'id', 'occurred_at_ms', 'level', 'kind', 'subsystem', 'event', 'message', 'project_id', 'correlation_id', 'context_json',
];
// The bytes of every part of an export but its last (persistence/logs/export.rs, CHUNK_BYTES).
const LOG_EXPORT_CHUNK_BYTES = 24 * 1024;
const MANAGED_ASSET = [
  'id', 'category_id', 'relative_path', 'nested_path', 'filename', 'extension', 'mime_type', 'size_bytes', 'modified_at',
  'source_animated', 'source_generation', 'is_present',
];
const ASSET = [...MANAGED_ASSET, 'last_seen_at', 'missing_since'];
const CATEGORY_ASSET = [...ASSET, 'created_at', 'updated_at'];
// An asset as processing reads it: its whole record.
const PROCESSED_ASSET = [
  'id', 'project_id', 'category_id', 'relative_path', 'nested_path', 'filename', 'extension', 'mime_type', 'size_bytes', 'modified_at',
  'source_animated', 'source_generation', 'is_present', 'last_seen_at', 'missing_since', 'generated_by', 'generated_source_asset_id',
  'generated_source_relative_path', 'generated_mode', 'generated_variant', 'generated_output_sha256', 'generated_watermark_id',
  'created_at', 'updated_at',
];
// One where processing plans to write: also its output's provenance, and
// whether the asset it was made from still exists.
const DESTINATION_ASSET = [...PROCESSED_ASSET, 'generated_output_provenance', 'generated_source_exists'];
const ARTIFACT = [
  'id', 'project_id', 'relative_path', 'kind', 'generated_by', 'generated_mode', 'generated_watermark_id', 'sha256', 'size_bytes',
  'output_provenance', 'created_at', 'updated_at',
];
const LIBRARY_ASSET = [...ASSET, 'project_id', 'category_display_name', 'category_directory_slug', 'category_enabled'];
// A library asset's project, told once and named on each of its assets.
const OWNER = ['project_id', 'project_title', 'project_status', 'project_type', 'project_dir'];
const SLIDE = [
  'id', 'project_id', 'relative_path', 'filename', 'extension', 'mime_type', 'is_present', 'size_bytes', 'modified_at',
  'source_animated', 'source_generation',
];
// An asset asked for by its id, with what is shown of its project.
const NAMED_ASSET = [...SLIDE, 'project_title', 'project_is_archived'];
const ASSET_RELEASE = ['release_id', 'title', 'published_date', 'release_archived_at', 'role', 'sort_order'];
const RELEASE = [
  'id', 'project_id', 'title', 'description', 'notes', 'planned_date', 'planned_time', 'published_date', 'patreon_url',
  'created_at', 'updated_at', 'archived_at', 'project_status',
];
// A release of a list: with its project, how many assets it has and how many of
// those are missing.
const LISTED_RELEASE = [
  ...RELEASE, 'project_title', 'project_type', 'project_updated_at', 'selected_asset_count', 'missing_asset_count',
];
const CALENDAR_RELEASE = [
  'id', 'project_id', 'project_title', 'project_status', 'project_archived_at', 'title', 'notes', 'planned_date', 'planned_time',
  'published_date',
];
const RELEASE_ASSET = [
  'release_id', 'asset_id', 'role', 'sort_order', 'created_at', 'project_id', 'category_id', 'relative_path', 'nested_path',
  'filename', 'extension', 'mime_type', 'size_bytes', 'modified_at', 'source_animated', 'source_generation', 'is_present',
  'last_seen_at', 'missing_since', 'asset_created_at', 'asset_updated_at',
];
const RELEASE_PLATFORM = [
  'release_id', 'platform', 'is_selected', 'status', 'attempts', 'prepared_at', 'posted_at', 'updated_at',
];
const PRESET = ['id', 'operation_type', 'display_name', 'system_key', 'config_version', 'created_at', 'updated_at', 'config'];
const SCALE_MAP = ['id', 'display_name', 'system_key', 'created_at', 'updated_at', 'definition'];
const WATERMARK = [
  'id', 'display_name', 'width', 'height', 'created_at', 'updated_at', 'source_relative_path', 'source_present', 'storage_key', 'sha256',
];
const BOOK = ['id', 'title', 'sort_order', 'created_at', 'updated_at'];
const CHAPTER = ['id', 'book_id', 'title', 'sort_order', 'created_at', 'updated_at'];
const PAGE = ['id', 'book_id', 'chapter_id', 'title', 'sort_order', 'created_at', 'updated_at'];
const ENTRY = ['type', 'id', 'sort_order'];
const COVER_ASSET = [
  'project_id', 'relative_path', 'filename', 'extension', 'mime_type', 'is_present', 'size_bytes', 'modified_at',
  'source_animated', 'source_generation',
];
const MANAGED_IMAGE = ['id', 'storage_key', 'namespace', 'mime_type', 'size_bytes', 'width', 'height', 'sha256', 'created_at'];
const NOTE = ['id', 'book_id', 'chapter_id', 'title', 'content', 'sort_order', 'created_at', 'updated_at'];
const REVISION = ['id', 'created_at'];
const REVISION_TEXT = ['id', 'note_id', 'title', 'content', 'source_updated_at', 'created_at', 'readable'];
const DELETION = [
  'deletionId', 'noteId', 'bookId', 'chapterId', 'createdAt', 'expiresAt', 'restoredAt', 'status', 'refusal', 'title',
];
const MEMBER = ['asset_id', 'role', 'sort_order', 'is_present'];
const SHOWN_MEMBER = [
  ...MEMBER, 'category_id', 'relative_path', 'nested_path', 'filename', 'extension', 'mime_type', 'size_bytes',
  'modified_at', 'source_animated', 'source_generation', 'last_seen_at', 'missing_since',
];

// The most Page texts one read asks for.
const TEXTS_PER_READ = 100;
// The most Books one read is asked the covers of, and the most projects or
// assets one is asked for by id: a request names each.
const COVERS_PER_READ = 1000;
const NAMED_PER_READ = 3000;
// The most bytes of ids and paths one processing read names, which leaves its
// request within the protocol's frame of 64 KiB.
const QUERY_BYTES = 48 * 1024;

const TOO_LARGE = 'There are too many matching items to show at once. Narrow the filters, for example by category, extension or '
  + 'search, and try again. Choosing a smaller page size may not be enough on its own.';
const BUSY = 'CreatorCrate is busy reading the catalogue. Try again in a moment.';
const UNAVAILABLE = 'The catalogue cannot be read right now. Try again in a moment.';

/** A catalogue read that has no answer: `status` and `message` are for the page that asked. */
export class CatalogueReadError extends Error {
  constructor(status, code, message, { cause } = {}) {
    super(message, cause === undefined ? undefined : { cause });
    this.name = 'CatalogueReadError';
    this.status = status;
    this.code = code;
    this.expose = true;
  }
}

// What a failed read tells the page. A refusal of the request's own authority
// is the request's, not the catalogue's, and keeps its meaning.
function presented(err) {
  if (refusesAuthority(err)) return err;
  const code = err?.code;
  if (code === 'read_snapshot_too_large') return new CatalogueReadError(422, code, TOO_LARGE, { cause: err });
  if (code === 'read_snapshot_allocation_failed' || code === 'native_busy' || code === 'read_capacity') {
    return new CatalogueReadError(503, code, BUSY, { cause: err });
  }
  return new CatalogueReadError(503, code ?? 'catalogue_unavailable', UNAVAILABLE, { cause: err });
}

function rowOf(columns, values, row = {}) {
  for (let index = 0; index < columns.length; index += 1) row[columns[index]] = values[index + 1];
  return row;
}

const positive = (value) => Number.isSafeInteger(value) && value > 0;
const chunksOf = (values, size) => (
  Array.from({ length: Math.ceil(values.length / size) }, (_, index) => values.slice(index * size, (index + 1) * size))
);
/**
 * The members of `lists` (`{ name: values }`) as the queries of as few reads
 * as name them all within `QUERY_BYTES` each, in order; at least one. A path
 * too long for a read of its own is left out: no file can have it.
 */
function queriesOf(lists) {
  const queries = [];
  let bytes = Infinity;
  const begin = () => {
    queries.push(Object.fromEntries(Object.keys(lists).map((name) => [name, []])));
    bytes = 0;
  };
  for (const [name, values] of Object.entries(lists)) {
    for (const value of values) {
      const size = Buffer.byteLength(JSON.stringify(value)) + 1;
      if (size > QUERY_BYTES) continue;
      if (bytes + size > QUERY_BYTES) begin();
      queries.at(-1)[name].push(value);
      bytes += size;
    }
  }
  if (queries.length === 0) begin();
  return queries;
}
// SQLite's NOCASE order: ASCII letters alone are folded, and texts compare by
// their UTF-8 bytes.
const folded = (text) => Buffer.from(text.replace(/[A-Z]/g, (letter) => letter.toLowerCase()));
const listOf = (value) => (Array.isArray(value) ? value : [value]);
const projectSubject = (id) => `project:${id}`;

function idsOf(values) {
  return [...new Set(listOf(values).filter(positive))].sort((left, right) => left - right);
}

function extensionsOf(value) {
  if (value === undefined || value === null || value === '') return [];
  return [...new Set(listOf(value)
    .filter((candidate) => typeof candidate === 'string')
    .map((candidate) => candidate.trim().replace(/^\./, '').toLowerCase())
    .filter((candidate) => candidate !== '' && !candidate.startsWith('.')))]
    .sort();
}

const oneOf = (value, choices, fallback) => (choices.includes(value) ? value : fallback);

function filtersOf(filters, sorts) {
  return {
    search: filters.search ? String(filters.search) : null,
    extensions: extensionsOf(filters.extensions ?? filters.extension),
    presence: oneOf(filters.presence, ['present', 'missing'], 'all'),
    usage: oneOf(filters.usage, ['used', 'unused'], 'all'),
    tags: idsOf(filters.tags ?? filters.tag ?? []),
    sort: oneOf(filters.sort, sorts, 'filename'),
    order: filters.order === 'desc' ? 'desc' : 'asc',
  };
}

// JSON writes NaN and the infinities as null and leaves out what is
// undefined, and a read without a page size is one of every row: only
// `pageSize: 'all'` may ask for that.
function finite(name, value) {
  if (!Number.isFinite(value)) throw new TypeError(`Catalogue ${name} must be a finite number.`);
  return value;
}

// A page number of any size asks for the last page; no larger one can be
// written exactly.
const pageOf = (page) => Math.min(Number.MAX_SAFE_INTEGER, Math.max(1, finite('page', page)));

// `pageSize: 'all'` asks for every row; its rows are then the slideshow too.
function pagingOf({ page = 1, pageSize = 25 }) {
  const all = pageSize === 'all';
  return {
    page: all ? 1 : pageOf(page),
    page_size: all ? null : Math.max(1, finite('pageSize', pageSize)),
    slideshow: !all,
  };
}

const PROJECT_SORTS = ['modified', 'size', 'category'];
const LIBRARY_SORTS = [...PROJECT_SORTS, 'project'];

// A dimension that was asked for but names nothing usable matches nothing,
// rather than silently meaning every project.
function projectScope({ projectIds, projectId, projectTypes } = {}) {
  const ids = projectIds ?? projectId;
  const typed = projectTypes ?? null;
  const restricted = (value) => value !== null && value !== undefined && listOf(value).length > 0;
  return {
    projects: restricted(ids) ? idsOf(ids) : null,
    types: restricted(typed) ? [...new Set(listOf(typed).filter((type) => typeof type === 'string' && type !== ''))].sort() : null,
  };
}

function libraryCategories({ categories, category }) {
  const values = listOf(categories ?? category ?? []).filter((value) => value !== '' && value !== 'all');
  if (values.length === 0) return { categories: null, uncategorized: false };
  const named = [...new Set(values.filter((value) => typeof value === 'string'))].sort();
  return { categories: named.filter((value) => value !== 'uncategorized'), uncategorized: named.includes('uncategorized') };
}

const OPTION_VALUE = /^[a-z0-9]+(?:-[a-z0-9]+)*$/;
function optionValues(value) {
  return [...new Set(listOf(value)
    .filter((candidate) => typeof candidate === 'string' && candidate !== 'all' && OPTION_VALUE.test(candidate)))];
}

// Collects what follows assets: each asset record begins one, and the tags
// and releases after it are its own.
function assetTaker(columns, base) {
  const rows = [];
  let tagIds;
  let releases;
  return {
    rows,
    take(kind, values) {
      if (kind === KIND.ASSET) {
        tagIds = [];
        releases = [];
        rows.push(Object.assign(rowOf(columns, values, base()), { tag_ids: tagIds, releases }));
      } else if (kind === KIND.ASSET_TAG) {
        tagIds.push(values[1]);
      } else if (kind === KIND.ASSET_RELEASE) {
        releases.push(rowOf(ASSET_RELEASE, values));
      } else {
        return false;
      }
      return true;
    },
  };
}

function navigationCounts(rows) {
  const counts = { total: 0, uncategorized: 0, missing: 0, byCategoryId: {} };
  for (const [, categoryId, total, missing] of rows) {
    counts.total += total;
    counts.missing += missing;
    if (categoryId === null) counts.uncategorized = total;
    else counts.byCategoryId[categoryId] = total;
  }
  return counts;
}

// The assets of one project with their category, tags (in the catalogue's
// order) and releases attached, as the Project Assets pages present them.
function presentProjectAssets(rows, { categories, tags, project }) {
  const categoryById = new Map(categories.map((category) => [category.id, category]));
  const orderOf = new Map(tags.map((tag, index) => [tag.id, index]));
  return rows.map(({ releases, ...row }) => {
    const category = row.category_id === null ? undefined : categoryById.get(row.category_id);
    return {
      ...row,
      category_display_name: category?.display_name ?? null,
      category_directory_slug: category?.directory_slug ?? null,
      category_enabled: category?.enabled ?? null,
      category_display_order: category?.display_order ?? null,
      tags: row.tag_ids.map((id) => orderOf.get(id)).sort((left, right) => left - right).map((index) => tags[index]),
      release_usage_count: releases.length,
      release_usage: releases.map((release) => ({
        asset_id: row.id,
        ...release,
        project_status: project?.status ?? null,
        project_archived_at: project?.archived_at ?? null,
      })),
    };
  });
}

// A project's main image: `{ selection, asset }`.
function imageOf([, projectId, assetId, provenance, ...asset]) {
  return {
    selection: { project_id: projectId, asset_id: assetId, provenance },
    asset: asset[0] === null ? null : rowOf(SLIDE, [null, ...asset]),
  };
}

// Summaries by project id, from the records that follow each summary.
function summaryTaker() {
  const byProjectId = new Map();
  let current;
  return {
    byProjectId,
    take(kind, values) {
      if (kind === KIND.SUMMARY) {
        current = { assetCount: values[2], missingAssetCount: values[3], primaryImage: null, tags: [] };
        byProjectId.set(values[1], current);
      } else if (kind === KIND.PRIMARY) {
        current.primaryImage = imageOf(values);
      } else if (kind === KIND.SUMMARY_TAG) {
        current.tags.push({ displayName: values[1] });
      } else {
        return false;
      }
      return true;
    },
  };
}

/** Where the platforms of releases stand, by release: every release has a list. */
function platformTaker() {
  const byReleaseId = new Map();
  const of = (id) => {
    if (!byReleaseId.has(id)) byReleaseId.set(id, []);
    return byReleaseId.get(id);
  };
  return {
    take(kind, values) {
      if (kind !== KIND.RELEASE_PLATFORM) return false;
      of(values[1]).push(rowOf(RELEASE_PLATFORM, values));
      return true;
    },
    attached: (releases) => releases.map((release) => ({ ...release, platforms: of(release.id) })),
  };
}

/**
 * @param {object} opts
 * @param {object} [opts.connection] - the hosted worker connection
 * @param {() => object} [opts.channel] - its job channel (for tests)
 */
export function createCatalogueReads({ connection = null, channel: given = null } = {}) {
  if (!connection && !given) throw new TypeError('createCatalogueReads requires the hosted worker connection.');
  const channelOf = () => (given ? given() : nativeJobChannel(connection));

  // One read: `begin()` gives `{ take(kind, values), end() }` for each attempt.
  async function paged(type, read, subject, query, begin) {
    const fields = { read, ...(subject === null ? {} : { subject }), query };
    try {
      return await channelOf().readPaged(type, fields, () => {
        const taker = begin();
        return {
          record(values) {
            if (taker.take(values[0], values) === false) throw new TypeError(`the "${read}" read answered an unknown record`);
          },
          end: () => taker.end(),
        };
      });
    } catch (err) {
      throw presented(err);
    }
  }

  // A read of rows of one kind.
  function rowsOf(type, read, subject, query, map) {
    return paged(type, read, subject, query, () => {
      const rows = [];
      return { take: (_, values) => { rows.push(map(values)); }, end: () => rows };
    });
  }

  function assetPage(type, subject, query, columns, base, finish) {
    return paged(type, 'page', subject, query, () => {
      const assets = assetTaker(columns, base);
      const page = {
        categories: [], tags: [], projectTags: [], owners: new Map(),
      };
      const slides = [];
      return {
        take(kind, values) {
          if (assets.take(kind, values)) return true;
          if (kind === KIND.HEAD) [, page.total, page.page, page.pageCount] = values;
          else if (kind === KIND.CATEGORY) page.categories.push(rowOf(CATEGORY, values));
          else if (kind === KIND.TAG) page.tags.push(rowOf(TAG, values));
          else if (kind === KIND.PROJECT_TAG) page.projectTags.push({ projectId: values[1], tagId: values[2] });
          else if (kind === KIND.OWNER) page.owners.set(values[1], rowOf(OWNER, values));
          else if (kind === KIND.SLIDE) slides.push(rowOf(SLIDE, values));
          else return false;
          return true;
        },
        end() {
          const rows = finish(assets.rows, page);
          return {
            total: page.total, page: page.page, pageCount: page.pageCount, tags: page.tags, projectTags: page.projectTags,
            rows, slideshow: query.slideshow ? slides : rows,
          };
        },
      };
    });
  }

  function picked(rows, limit, cursorOf) {
    const page = rows.length > limit ? rows.slice(0, limit) : rows;
    return { rows: page, nextCursor: rows.length > limit ? encodeAssetPickerCursor(cursorOf(page.at(-1))) : null };
  }

  const projects = Object.freeze({
    /** One project's record, or null. */
    async find(projectId) {
      if (!positive(projectId)) return null;
      const [project] = await rowsOf('catalogue_projects', 'project', projectSubject(projectId), {}, (values) => rowOf(PROJECT, values));
      return project ?? null;
    },

    /** Those of `projectIds` that exist, archived ones included, by id. */
    async named(projectIds) {
      const found = new Map();
      for (const ids of chunksOf(idsOf(projectIds), NAMED_PER_READ)) {
        // eslint-disable-next-line no-await-in-loop
        const { rows } = await projects.list({ projectIds: ids, includeArchived: true, limit: ids.length });
        for (const project of rows) found.set(project.id, project);
      }
      return found;
    },

    /**
     * A project's categories in their order, disabled ones included, or null
     * without the project; and, with `category`, whether that id is another
     * project's (`foreign`).
     */
    async categories(projectId, { category = null } = {}) {
      if (!positive(projectId)) return null;
      return paged('catalogue_projects', 'categories', projectSubject(projectId), { category }, () => {
        const told = { project: null, categories: [], foreign: false };
        return {
          take(kind, values) {
            if (kind === KIND.PROJECT) told.project = rowOf(PROJECT, values);
            else if (kind === KIND.CATEGORY) told.categories.push(rowOf(CATEGORY, values, { project_id: projectId }));
            else if (kind === KIND.OPTION) told.foreign = true;
            else return false;
            return true;
          },
          end: () => told.project && told,
        };
      });
    },

    /** A project's main image, `{ selection, asset }`, both null when it has none; null without the project. */
    async primaryImage(projectId) {
      if (!positive(projectId)) return null;
      const [found] = await rowsOf('catalogue_projects', 'primary_image', projectSubject(projectId), {}, imageOf);
      if (!found) return null;
      return found.asset === null ? { selection: null, asset: null } : found;
    },

    /**
     * One page of the project list, `{ rows, total, totalProjects }`, under
     * the options of the Projects page: `total` of those that match,
     * `totalProjects` of every project, archived ones included. With `summaries`, also `summaries`: each listed
     * project's asset totals, primary image and tags, by project id.
     */
    list(options = {}) {
      const {
        status, statuses, projectType, projectTypes, search, tagId, tagIds, projectId, projectIds,
        includeArchived = false, sortBy, order = 'desc', limit = 25, offset = 0, tieBreakById = false, summaries = false,
      } = options;
      const requested = projectIds === undefined ? projectId : projectIds;
      const restricted = requested !== undefined && requested !== null && listOf(requested).length > 0;
      const query = {
        statuses: optionValues(statuses === undefined ? status : statuses),
        types: optionValues(projectTypes === undefined ? projectType : projectTypes),
        search: typeof search === 'string' && search.trim() !== '' ? search.trim() : null,
        tags: idsOf(tagIds === undefined ? tagId : tagIds),
        projects: restricted ? idsOf(requested) : null,
        include_archived: Boolean(includeArchived),
        sort: oneOf(sortBy, ['created', 'title'], 'updated'),
        order: order === 'asc' ? 'asc' : 'desc',
        tie_break_by_id: Boolean(tieBreakById),
        limit,
        offset,
        summaries: Boolean(summaries),
      };
      return paged('catalogue_projects', 'list', null, query, () => {
        const rows = [];
        const summary = summaryTaker();
        let total = 0;
        let totalProjects = 0;
        return {
          take(kind, values) {
            if (kind === KIND.HEAD) [, total, totalProjects] = values;
            else if (kind === KIND.PROJECT) rows.push(rowOf(PROJECT, values));
            else return summary.take(kind, values);
            return true;
          },
          end: () => ({ rows, total, totalProjects, ...(summaries ? { summaries: summary.byProjectId } : {}) }),
        };
      });
    },

    /**
     * The Dashboard's project facts: the `limit` most recently updated active
     * projects (`rows`, `total`), active projects by status, the missing
     * assets of every active project, and the summaries of the listed
     * projects and of `also`.
     */
    dashboard({ limit, also = [] }) {
      return paged('catalogue_projects', 'dashboard', null, { limit, also: idsOf(also) }, () => {
        const rows = [];
        const statusCounts = {};
        const summary = summaryTaker();
        let total = 0;
        let missingAssetCount = 0;
        return {
          take(kind, values) {
            if (kind === KIND.HEAD) [, total, missingAssetCount] = values;
            else if (kind === KIND.STATUS) statusCounts[values[1]] = values[2];
            else if (kind === KIND.PROJECT) rows.push(rowOf(PROJECT, values));
            else return summary.take(kind, values);
            return true;
          },
          end: () => ({ rows, total, statusCounts, missingAssetCount, summaries: summary.byProjectId }),
        };
      });
    },

    /**
     * One project with its navigation counts and summary, or null.
     * `ownership` is what the database alone tells of its directory's
     * ownership: `attention` where an operator can establish it,
     * `unavailable` while that is Core's to do, or null.
     */
    workspace(projectId) {
      if (!positive(projectId)) return Promise.resolve(null);
      return paged('catalogue_projects', 'workspace', projectSubject(projectId), {}, () => {
        const navigation = [];
        const summary = summaryTaker();
        let project = null;
        let ownership = null;
        return {
          take(kind, values) {
            if (kind === KIND.PROJECT) project = rowOf(PROJECT, values);
            else if (kind === KIND.OWNERSHIP) [, ownership] = values;
            else if (kind === KIND.NAVIGATION) navigation.push(values);
            else return summary.take(kind, values);
            return true;
          },
          end: () => project && {
            project, ownership, navigation: navigationCounts(navigation), summary: summary.byProjectId.get(projectId),
          },
        };
      });
    },

    /**
     * How the ownership of the project's directory stands, as Core finds it in
     * the projects' storage now (project-ownership-client.js), or null without
     * the project.
     */
    async ownershipRecovery(projectId) {
      if (!positive(projectId)) return null;
      const fields = { read: OWNERSHIP_READ, subject: projectSubject(projectId), query: {} };
      try {
        return await channelOf().read('catalogue_projects', fields, { pollMs: 5, consume: ({ recovery }) => recovery });
      } catch (err) {
        throw presented(err);
      }
    },

    /** Every active project as `{ id, title }`, then those of `selected` that are archived. */
    options(selected = []) {
      return rowsOf('catalogue_projects', 'options', null, { selected: idsOf(selected) }, ([, id, title]) => ({ id, title }));
    },

    /** Every project as `{ id, title, status, archived_at }`. */
    calendarOptions() {
      return rowsOf('catalogue_projects', 'calendar_options', null, {}, (values) => (
        rowOf(['id', 'title', 'status', 'archived_at'], values)
      ));
    },
  });

  const assets = Object.freeze({
    /**
     * What a project's asset pages are normalized and framed with, or null
     * when the project does not exist. `otherExtensions` are those of
     * `extensions` that only other projects' assets have.
     */
    context(projectId, { extensions = [] } = {}) {
      if (!positive(projectId)) return Promise.resolve(null);
      return paged('catalogue_assets', 'context', projectSubject(projectId), { extensions: extensionsOf(extensions) }, () => {
        const context = { project: null, categories: [], extensions: [], otherExtensions: [], tags: [] };
        const navigation = [];
        return {
          take(kind, values) {
            if (kind === KIND.PROJECT) context.project = rowOf(PROJECT, values);
            else if (kind === KIND.CATEGORY) context.categories.push(rowOf(CATEGORY, values));
            else if (kind === KIND.EXTENSION) (values[2] === 1 ? context.otherExtensions : context.extensions).push(values[1]);
            else if (kind === KIND.TAG) context.tags.push(rowOf(TAG, values));
            else if (kind === KIND.NAVIGATION) navigation.push(values);
            else return false;
            return true;
          },
          end: () => context.project && { ...context, navigation: navigationCounts(navigation) },
        };
      });
    },

    /**
     * One page (or, with `pageSize: 'all'`, every one) of the assets of
     * `project` that match, each with its category, tags and releases, the
     * page answered, and the complete slideshow. A page beyond the last is
     * the last.
     */
    async page(project, filters = {}) {
      const category = filters.category === 'uncategorized' || positive(filters.category) ? filters.category : null;
      const query = { ...filtersOf(filters, PROJECT_SORTS), category, ...pagingOf(filters) };
      return assetPage('catalogue_assets', projectSubject(project.id), query, ASSET, () => ({ project_id: project.id }), (rows, page) => (
        presentProjectAssets(rows, { categories: page.categories, tags: page.tags, project })
      ));
    },

    /**
     * One asset of a project with its position among those that match
     * (`filtered_position`, null when it does not), its neighbours and the
     * matching total; null without the project, `asset` null without it.
     */
    asset(projectId, assetId, filters = {}) {
      if (!positive(projectId) || !positive(assetId)) return Promise.resolve(null);
      const category = filters.category === 'uncategorized' || positive(filters.category) ? filters.category : null;
      const query = { ...filtersOf(filters, PROJECT_SORTS), category, asset: assetId };
      return paged('catalogue_assets', 'asset', projectSubject(projectId), query, () => {
        const taken = assetTaker(ASSET, () => ({ project_id: projectId }));
        const categories = [];
        const extensions = [];
        let project = null;
        let place = [];
        return {
          take(kind, values) {
            if (taken.take(kind, values)) return true;
            if (kind === KIND.PROJECT) project = rowOf(PROJECT, values);
            else if (kind === KIND.CATEGORY) categories.push(rowOf(CATEGORY, values));
            else if (kind === KIND.EXTENSION) extensions.push(values[1]);
            else if (kind === KIND.HEAD) [, ...place] = values;
            else return false;
            return true;
          },
          end() {
            if (!project) return null;
            const [asset] = presentProjectAssets(taken.rows.map((row) => ({ ...row, tag_ids: [] })), { categories, tags: [], project });
            const [position, previous, next, total] = place;
            return {
              project,
              categories,
              extensions,
              asset: asset ? {
                ...asset, filtered_position: position, previous_asset_id: previous, next_asset_id: next, filtered_total: total,
              } : null,
            };
          },
        };
      });
    },

    /**
     * Every asset of one category of `project` (`rows`), with its category,
     * tags and releases, and the tags its project adds.
     */
    category(project, categoryId, { sort = 'filename', order = 'asc' } = {}) {
      if (!positive(categoryId)) return Promise.resolve({ rows: [], tags: [], projectTags: [] });
      const query = { category: categoryId, sort: oneOf(sort, PROJECT_SORTS, 'filename'), order: order === 'desc' ? 'desc' : 'asc' };
      return paged('catalogue_assets', 'category', projectSubject(project.id), query, () => {
        const taken = assetTaker(CATEGORY_ASSET, () => ({ project_id: project.id }));
        const categories = [];
        const tags = [];
        const projectTags = [];
        return {
          take(kind, values) {
            if (taken.take(kind, values)) return true;
            if (kind === KIND.CATEGORY) categories.push(rowOf(CATEGORY, values));
            else if (kind === KIND.TAG) tags.push(rowOf(TAG, values));
            else if (kind === KIND.PROJECT_TAG) projectTags.push({ projectId: values[1], tagId: values[2] });
            else return false;
            return true;
          },
          end() {
            const rows = presentProjectAssets(taken.rows, { categories, tags, project }).map((row) => {
              const owned = row.category_display_name !== null;
              return { ...row, category_record_id: owned ? categoryId : null, category_project_id: owned ? project.id : null };
            });
            return { rows, tags, projectTags };
          },
        };
      });
    },

    /** The id of every asset of a project, present or missing. */
    ids(projectId) {
      if (!positive(projectId)) return Promise.resolve([]);
      return rowsOf('catalogue_assets', 'ids', projectSubject(projectId), {}, ([, id]) => id);
    },

    /**
     * Those of `assetIds` that exist, of whatever project and present or
     * not, each with `project_title` and `project_is_archived`: by project
     * title, then filename. Many are taken in several reads; what is told of
     * one does not depend on another.
     */
    async named(assetIds) {
      const chunks = chunksOf(idsOf(assetIds), NAMED_PER_READ);
      const rows = [];
      for (const ids of chunks) {
        // eslint-disable-next-line no-await-in-loop
        rows.push(...await rowsOf('catalogue_assets', 'named', null, { assets: ids }, (values) => rowOf(NAMED_ASSET, values)));
      }
      if (chunks.length < 2) return rows;
      return rows
        .map((row) => ({ row, texts: [row.project_title, row.filename, row.relative_path].map(folded) }))
        .sort(({ row: left, texts: [title, filename, relative] }, { row: right, texts }) => (
          Buffer.compare(title, texts[0]) || left.project_id - right.project_id
            || Buffer.compare(filename, texts[1]) || Buffer.compare(relative, texts[2]) || left.id - right.id
        ))
        .map(({ row }) => row);
    },

    /**
     * What processing is asked to work on: `{ project, categories, assets }`,
     * or null without the project. `assets` has, by id, those of `assetIds`
     * that exist, of whatever project and present or not, and by filename the
     * project's present assets in `directories`, each `{ relativePath,
     * recursive }` with '' for the project's own. One snapshot, but for more
     * than one request can name: then what is told of one asset does not
     * depend on another.
     */
    async processingScope(projectId, { assetIds = [], directories = [] } = {}) {
      if (!positive(projectId)) return null;
      const told = { project: null, categories: [], assets: new Map() };
      const queries = queriesOf({
        directories: directories.map(({ relativePath, recursive }) => [relativePath.toWellFormed(), recursive === true]),
        assets: idsOf(assetIds),
      });
      for (const query of queries) {
        // eslint-disable-next-line no-await-in-loop
        const part = await paged('catalogue_assets', 'processing_scope', projectSubject(projectId), query, () => {
          const taken = { project: null, categories: [], assets: [] };
          return {
            take(kind, values) {
              if (kind === KIND.PROJECT) taken.project = rowOf(PROJECT, values);
              else if (kind === KIND.CATEGORY) taken.categories.push(rowOf(CATEGORY, values, { project_id: projectId }));
              else if (kind === KIND.ASSET) taken.assets.push(rowOf(PROCESSED_ASSET, values));
              else return false;
              return true;
            },
            end: () => taken,
          };
        });
        if (part.project === null) return null;
        Object.assign(told, { project: part.project, categories: part.categories });
        for (const asset of part.assets) told.assets.set(asset.id, asset);
      }
      if (queries.length > 1) {
        const named = [...told.assets.values()].map((asset) => ({ asset, name: folded(asset.filename) }));
        named.sort((left, right) => Buffer.compare(left.name, right.name) || left.asset.id - right.asset.id);
        told.assets = new Map(named.map(({ asset }) => [asset.id, asset]));
      }
      return told;
    },

    /**
     * What is recorded where processing plans to write: `{ assets, artifacts,
     * published }`, the project's assets and its other generated files by
     * their exact path among `paths`, and the ids among `assetIds` that a
     * published release has. Snapshots as for `processingScope`.
     */
    async processingDestinations(projectId, { paths = [], assetIds = [] } = {}) {
      const told = { assets: new Map(), artifacts: new Map(), published: new Set() };
      const lists = { paths: [...new Set(paths.map((path) => path.toWellFormed()))], assets: idsOf(assetIds) };
      if (!positive(projectId) || (lists.paths.length === 0 && lists.assets.length === 0)) return told;
      for (const query of queriesOf(lists)) {
        // eslint-disable-next-line no-await-in-loop
        const rows = await rowsOf('catalogue_assets', 'processing_destinations', projectSubject(projectId), query, (values) => values);
        for (const values of rows) {
          if (values[0] === KIND.PUBLISHED) told.published.add(values[1]);
          else if (values[0] === KIND.ARTIFACT) told.artifacts.set(values[3], rowOf(ARTIFACT, values));
          else told.assets.set(values[4], rowOf(DESTINATION_ASSET, values));
        }
      }
      return told;
    },

    /** Whether the project has the asset, present or missing. */
    async has(projectId, assetId) {
      if (!positive(projectId) || !positive(assetId)) return false;
      const fields = { read: 'asset_presence', subject: projectSubject(projectId), query: { asset: assetId } };
      try {
        return await channelOf().read('catalogue_assets', fields, { pollMs: 2, consume: ({ present }) => present === true });
      } catch (err) {
        throw presented(err);
      }
    },
  });

  const library = Object.freeze({
    /** What the asset library is normalized and framed with, its extensions within the given projects and types. */
    context(scope = {}) {
      return paged('catalogue_library', 'context', null, projectScope(scope), () => {
        const context = { hasAnyAssets: false, categoryDefaults: [], extensions: [], projects: [], tags: [] };
        return {
          take(kind, values) {
            if (kind === KIND.HEAD) context.hasAnyAssets = values[1] === 1;
            else if (kind === KIND.CATEGORY) context.categoryDefaults.push(rowOf(CATEGORY, values));
            else if (kind === KIND.EXTENSION) context.extensions.push(values[1]);
            else if (kind === KIND.OPTION) context.projects.push({ id: values[1], title: values[2] });
            else if (kind === KIND.TAG) context.tags.push(rowOf(TAG, values));
            else return false;
            return true;
          },
          end: () => context,
        };
      });
    },

    /** The extensions of every asset, of active projects or with `includeArchived` of all. */
    extensions({ includeArchived = false } = {}) {
      return rowsOf('catalogue_library', 'extensions', null, { include_archived: includeArchived }, ([, extension]) => extension);
    },

    /**
     * One page (or every one) of the assets of active projects that match,
     * as `assets.page`: each row carries its category, project, own
     * `tag_ids` and `releases`; `projectTags` are the tags its project adds.
     */
    async page(filters = {}) {
      const query = {
        ...filtersOf(filters, LIBRARY_SORTS), ...projectScope(filters), ...libraryCategories(filters), ...pagingOf(filters),
      };
      return assetPage('catalogue_library', null, query, LIBRARY_ASSET, () => ({}), (rows, { owners }) => (
        rows.map((row) => ({ ...row, ...owners.get(row.project_id) }))
      ));
    },
  });

  // One release: `{ release, project, platforms }` and, when `complete`, its
  // `assets` in their order, its project's `categories` and what can be done
  // about its preparation (`action`, `{ mode, sessionId? }` or null).
  function oneRelease(releaseId, complete) {
    if (!positive(releaseId)) return Promise.resolve(null);
    return paged('catalogue_releases', 'release', `release:${releaseId}`, { complete }, () => {
      const told = { release: null, project: null, platforms: [], assets: [], categories: [], action: null };
      return {
        take(kind, values) {
          if (kind === KIND.RELEASE) told.release = rowOf(RELEASE, values);
          else if (kind === KIND.PROJECT) told.project = rowOf(PROJECT, values);
          else if (kind === KIND.RELEASE_PLATFORM) told.platforms.push(rowOf(RELEASE_PLATFORM, values));
          else if (kind === KIND.RELEASE_ASSET) told.assets.push(rowOf(RELEASE_ASSET, values));
          else if (kind === KIND.CATEGORY) told.categories.push(rowOf(CATEGORY, values));
          else if (kind === KIND.RELEASE_ACTION) {
            told.action = { mode: values[1], ...(values[2] === null ? {} : { sessionId: values[2] }) };
          } else return false;
          return true;
        },
        end: () => told.release && told,
      };
    });
  }

  const releases = Object.freeze({
    /** One release's record, or null. */
    find: async (releaseId) => (await oneRelease(releaseId, false))?.release ?? null,

    /** `{ release, project, platforms }`, or null. */
    release: (releaseId) => oneRelease(releaseId, false),

    /** Everything a release's own page shows, or null. */
    detail: (releaseId) => oneRelease(releaseId, true),

    /**
     * One page of the releases that match, each with its `platforms`:
     * `{ rows, total, page, pageCount, any }`, `any` whether there is a
     * release at all.
     */
    list(query) {
      return paged('catalogue_releases', 'list', null, {
        search: query.search || null,
        projects: idsOf(query.projectIds ?? []),
        types: query.projectTypes ?? [],
        asset: query.assetId ?? null,
        schedule: query.schedule ?? 'any',
        today: query.today,
        include_archived: query.includeArchived === true,
        active_projects: query.activeProjects === true,
        sort: query.sortBy,
        order: query.order,
        page: pageOf(query.page),
        page_size: query.pageSize,
      }, () => {
        const rows = [];
        const platforms = platformTaker();
        let totals;
        return {
          take(kind, values) {
            if (kind === KIND.RELEASE_TOTALS) totals = values;
            else if (kind === KIND.LISTED_RELEASE) rows.push(rowOf(LISTED_RELEASE, values));
            else return platforms.take(kind, values);
            return true;
          },
          end: () => ({
            rows: platforms.attached(rows), total: totals[1], page: totals[2], pageCount: totals[3], any: totals[4] > 0,
          }),
        };
      });
    },

    /**
     * What a project's page shows of its releases: `active` (still to be
     * published) and `recent` (last changed), as many as the limits, each
     * with its `platforms`; the `assets` of the recent ones, by release;
     * how many releases there are; and how many missing assets one needs.
     */
    ofProject(projectId, { active: activeLimit, recent: recentLimit }) {
      return paged('catalogue_releases', 'project', projectSubject(projectId), { active: activeLimit, recent: recentLimit }, () => {
        const [active, recent, assets] = [[], [], new Map()];
        const platforms = platformTaker();
        let totals;
        return {
          take(kind, values) {
            if (kind === KIND.RELEASE_TOTALS) totals = values;
            else if (kind === KIND.ACTIVE_RELEASE) active.push(rowOf(RELEASE, values));
            else if (kind === KIND.LISTED_RELEASE) {
              recent.push(rowOf(RELEASE, values));
              assets.set(values[1], []);
            } else if (kind === KIND.RELEASE_ASSET) assets.get(values[1]).push(rowOf(RELEASE_ASSET, values));
            else return platforms.take(kind, values);
            return true;
          },
          end: () => ({
            active: platforms.attached(active), recent: platforms.attached(recent), assets, total: totals[1], missingAssets: totals[2],
          }),
        };
      });
    },

    /** The five releases of each project that changed last. */
    recentOf: (projectIds) => rowsOf(
      'catalogue_releases', 'recent', null, { projects: idsOf(projectIds) }, (values) => rowOf(RELEASE, values),
    ),

    /** The releases of a project that can still be given assets, by title: `{ id, title, project_status }`. */
    targets: (projectId) => rowsOf(
      'catalogue_releases', 'targets', projectSubject(projectId), {}, (values) => rowOf(['id', 'title', 'project_status'], values),
    ),

    /** Those of `assetIds` that exist: `{ id, project_id, is_present }`, by id. */
    async assetStates(assetIds) {
      const states = await rowsOf(
        'catalogue_releases', 'assets', null, { assets: idsOf(assetIds) }, (values) => rowOf(['id', 'project_id', 'is_present'], values),
      );
      return new Map(states.map((state) => [state.id, state]));
    },

    /**
     * The releases shown on a day from `from` until before `until`, in their
     * order, each with its `platforms`; and their projects' main images, by
     * project: `{ selection, asset }`.
     */
    calendar({ from, until, projectIds, projectTypes }) {
      return paged('catalogue_releases', 'calendar', null, {
        from, until, projects: idsOf(projectIds), types: projectTypes,
      }, () => {
        const rows = [];
        const platforms = platformTaker();
        const covers = new Map();
        return {
          take(kind, values) {
            if (kind === KIND.LISTED_RELEASE) rows.push(rowOf(CALENDAR_RELEASE, values));
            else if (kind === KIND.RELEASE_COVER) covers.set(values[1], imageOf(values));
            else return platforms.take(kind, values);
            return true;
          },
          end: () => ({ rows: platforms.attached(rows), covers }),
        };
      });
    },

    /**
     * Everything the Dashboard shows, in one snapshot: how many releases are
     * due when (`totals`); the releases of each list (`groups`, by `overdue`,
     * `today`, `next7`, `later`, `undated`, `published` and `retained`),
     * each with its `platforms`; what the days of the strip have; the next
     * open days; the projects as `projects.dashboard` tells them; and what is
     * next of every project told of, by project.
     */
    dashboard(days) {
      return paged('catalogue_releases', 'dashboard', null, {
        today: days.today,
        week_end: days.weekEnd,
        tomorrow: days.tomorrow,
        strip_from: days.stripStart,
        strip_until: days.stripEnd,
        later: days.limits.later,
        undated: days.limits.undated,
        published: days.limits.published,
        open_days: days.limits.openDays,
        projects: days.limits.projects,
        retained: idsOf(days.retained),
      }, () => {
        const listed = [];
        const platforms = platformTaker();
        const summary = summaryTaker();
        const told = { totals: null, days: [], openDays: [], projects: [], total: 0, missingAssetCount: 0, statusCounts: {}, next: new Map() };
        return {
          take(kind, values) {
            if (kind === KIND.RELEASE_TOTALS) {
              told.totals = rowOf(['overdue', 'today', 'next7', 'later', 'undated'], values);
            } else if (kind === KIND.LISTED_RELEASE) listed.push(rowOf([...LISTED_RELEASE, 'group'], values));
            else if (kind === KIND.DAY) told.days.push(rowOf(['date', 'overdue', 'scheduled', 'published'], values));
            else if (kind === KIND.OPEN_DAY) told.openDays.push(values[1]);
            else if (kind === KIND.HEAD) [, told.total, told.missingAssetCount] = values;
            else if (kind === KIND.STATUS) told.statusCounts[values[1]] = values[2];
            else if (kind === KIND.PROJECT) told.projects.push(rowOf(PROJECT, values));
            else if (kind === KIND.NEXT_RELEASE) {
              told.next.set(values[1], rowOf([
                'project_id', 'next_release_id', 'next_release_title', 'next_planned_date', 'next_planned_time', 'undated_count',
                'last_published_date',
              ], values));
            } else return platforms.take(kind, values) || summary.take(kind, values);
            return true;
          },
          end: () => ({
            ...told,
            groups: Object.groupBy(platforms.attached(listed), ({ group }) => group),
            summaries: summary.byProjectId,
          }),
        };
      });
    },

    /**
     * Everything a release's asset management shows, in one snapshot, or null
     * when the release does not exist. `query` is already normalized:
     * `{ search, extension, categoryId, selection, page, pageSize }`;
     * `describe` names assets to return although the page does not hold them.
     */
    async managedAssets(releaseId, query, { describe = [] } = {}) {
      if (!positive(releaseId)) return null;
      // Anything else that is no category would be written as null, which
      // asks for every category.
      if (query.categoryId !== null && query.categoryId !== undefined && !positive(query.categoryId)) {
        throw new TypeError('Manage Assets categoryId must be null or a positive safe integer.');
      }
      const all = query.pageSize === 'all';
      const asked = {
        search: query.search ? query.search.toLowerCase() : null,
        extension: query.extension ?? null,
        category: query.categoryId ?? null,
        selection: query.selection === 'all' ? 'all' : 'selected',
        page: all ? 1 : pageOf(query.page),
        page_size: all ? null : finite('pageSize', query.pageSize),
        described: idsOf(describe),
      };
      return paged('catalogue_release', 'assets', `release:${releaseId}`, asked, () => {
        const taken = { release: null, project: null, categories: [], extensions: [], members: [], rows: [], described: [] };
        const categoryNavigation = { totalCount: 0, uncategorizedCount: 0, byCategoryId: {} };
        const aggregates = { categoryNavigation, eligibleAssetCount: 0, eligibleCandidateCount: 0 };
        const asset = (values) => rowOf(MANAGED_ASSET, values, { project_id: taken.release.project_id });
        let head = null;
        return {
          take(kind, values) {
            if (kind === KIND.RELEASE) {
              taken.release = rowOf(RELEASE, values);
              taken.readOnly = values[RELEASE.length + 1] === 1;
            } else if (kind === KIND.PROJECT) taken.project = rowOf(PROJECT, values);
            else if (kind === KIND.CATEGORY) taken.categories.push(rowOf(CATEGORY, values));
            else if (kind === KIND.EXTENSION) taken.extensions.push(values[1]);
            else if (kind === KIND.MEMBER) {
              taken.members.push(taken.readOnly
                ? rowOf(SHOWN_MEMBER, values, { release_id: releaseId, project_id: taken.release.project_id })
                : rowOf(MEMBER, values));
            } else if (kind === KIND.AGGREGATE) {
              const [, categoryId, total, present, candidates] = values;
              categoryNavigation.totalCount += total;
              aggregates.eligibleAssetCount += present;
              aggregates.eligibleCandidateCount += candidates;
              if (categoryId === null) categoryNavigation.uncategorizedCount = total;
              else categoryNavigation.byCategoryId[categoryId] = total;
            } else if (kind === KIND.HEAD) head = values;
            else if (kind === KIND.ASSET) taken.rows.push(asset(values));
            else if (kind === KIND.HYDRATED) taken.described.push(asset(values));
            else return false;
            return true;
          },
          end: () => taken.release && {
            ...taken,
            aggregates,
            total: head?.[1] ?? null,
            candidateTotal: head?.[2] ?? null,
            page: head?.[3] ?? 1,
            pageCount: head?.[4] ?? 1,
          },
        };
      });
    },
  });

  const picker = Object.freeze({
    /** Projects by title, archived ones included: `{ rows: [{ id, title, is_archived }], nextCursor }`. */
    async projects(options = {}) {
      const query = normalizeAssetPickerQuery(options.query);
      const limit = normalizeAssetPickerLimit(options.limit);
      const cursor = decodeAssetPickerCursor(options.cursor, 'asset-picker-projects');
      if (cursor && (cursor.query !== query || typeof cursor.title !== 'string' || !positive(cursor.id))) {
        throw new AssetPickerCursorError();
      }
      const asked = { query, limit: limit + 1, after_text: cursor?.title ?? null, after_id: cursor?.id ?? null };
      const rows = await rowsOf('catalogue_picker', 'projects', null, asked, (values) => rowOf(['id', 'title', 'is_archived'], values));
      return picked(rows, limit, (last) => ({ scope: 'asset-picker-projects', query, title: last.title, id: last.id }));
    },

    /** One project's assets by filename, missing ones included: `{ rows, nextCursor }`. */
    async assets(options = {}) {
      const { projectId } = options;
      if (!positive(projectId)) throw new TypeError('Asset picker project ID must be a positive safe integer.');
      const query = normalizeAssetPickerQuery(options.query);
      const limit = normalizeAssetPickerLimit(options.limit);
      const cursor = decodeAssetPickerCursor(options.cursor, 'asset-picker-assets');
      if (cursor && (cursor.projectId !== projectId || cursor.query !== query || typeof cursor.filename !== 'string'
        || !positive(cursor.id))) {
        throw new AssetPickerCursorError();
      }
      const asked = { query, limit: limit + 1, after_text: cursor?.filename ?? null, after_id: cursor?.id ?? null };
      const rows = await rowsOf('catalogue_picker', 'assets', projectSubject(projectId), asked, (values) => (
        rowOf(['id', 'filename', 'relative_path', 'is_present'], values, { project_id: projectId })
      ));
      return picked(rows, limit, (last) => ({
        scope: 'asset-picker-assets', projectId, query, filename: last.filename, id: last.id,
      }));
    },

    /** Every asset of one project as the picker lists them, in one snapshot. */
    everyAsset(projectId) {
      return rowsOf('catalogue_picker', 'assets', projectSubject(projectId), { limit: null }, (values) => (
        rowOf(['id', 'filename', 'relative_path', 'is_present'], values, { project_id: projectId })
      ));
    },
  });

  // The tags of each project and asset named, in the catalogue's order.
  function assignedTaker(finish) {
    const byProjectId = new Map();
    const byAssetId = new Map();
    let known = false;
    return {
      take(kind, values) {
        if (kind === KIND.SUBJECT) known = true;
        else if (kind === KIND.TAG_OF_PROJECT || kind === KIND.TAG_OF_ASSET) {
          const of = kind === KIND.TAG_OF_PROJECT ? byProjectId : byAssetId;
          const [, id, ...tag] = values;
          if (!of.has(id)) of.set(id, []);
          of.get(id).push(rowOf(TAG, [null, ...tag]));
        } else return false;
        return true;
      },
      end: () => finish({ byProjectId, byAssetId, known }),
    };
  }

  const tags = Object.freeze({
    /** Every tag, in the catalogue's order: `{ id, display_name, normalized_name }`. */
    list: () => rowsOf('catalogue_tags', 'list', null, {}, (values) => rowOf(TAG, values)),

    /** One tag, or null. */
    async find(tagId) {
      if (!positive(tagId)) return null;
      return (await rowsOf('catalogue_tags', 'tag', `tag:${tagId}`, {}, (values) => rowOf(TAG, values)))[0] ?? null;
    },

    /** A project's tags, or null when there is no such project. */
    async ofProject(projectId) {
      if (!positive(projectId)) return null;
      return paged('catalogue_tags', 'project', projectSubject(projectId), {}, () => (
        assignedTaker(({ byProjectId, known }) => (known ? byProjectId.get(projectId) ?? [] : null))
      ));
    },

    /** An asset's own tags, or null when there is no such asset. */
    async ofAsset(assetId) {
      if (!positive(assetId)) return null;
      return paged('catalogue_tags', 'asset', `asset:${assetId}`, {}, () => (
        assignedTaker(({ byAssetId, known }) => (known ? byAssetId.get(assetId) ?? [] : null))
      ));
    },

    /** The tags of many projects and assets, one snapshot: `{ byProjectId, byAssetId }`, without those that have none. */
    async assigned({ projectIds = [], assetIds = [] }) {
      const query = { projects: idsOf(projectIds), assets: idsOf(assetIds) };
      if (query.projects.length === 0 && query.assets.length === 0) return { byProjectId: new Map(), byAssetId: new Map() };
      return paged('catalogue_tags', 'assigned', null, query, () => (
        assignedTaker(({ byProjectId, byAssetId }) => ({ byProjectId, byAssetId }))
      ));
    },
  });

  const options = Object.freeze({
    /**
     * The Project option catalogues, or only `kind` (`status` or
     * `projectType`), one snapshot, each in its order, with what refers to
     * each option.
     */
    catalogues(kind) {
      return paged('catalogue_options', 'catalogues', null, kind === undefined ? {} : { catalogue: kind }, () => {
        const catalogues = { status: [], projectType: [] };
        let current;
        return {
          take(record, values) {
            if (record === KIND.CATALOGUE) current = values[1] === 0 ? catalogues.status : catalogues.projectType;
            else if (record === KIND.CATALOGUE_OPTION) {
              const [, value, label, color, projectCount, newProjects, projectsPage, projectDefaultCount] = values;
              current.push({
                value,
                label,
                color,
                projectCount,
                newProjectsDefault: newProjects === 1,
                projectsPageDefault: projectsPage === 1,
                projectDefaultCount,
              });
            } else return false;
            return true;
          },
          end: () => catalogues,
        };
      });
    },
  });

  // A row whose column `document` is JSON text, or null for one Core cannot use.
  function documented(columns, document, values) {
    const row = rowOf(columns, values);
    row[document] = row[document] === null ? null : JSON.parse(row[document]);
    return row;
  }

  const processing = Object.freeze({
    /** Every preset, or those of one processing type, by type and name; `config` is null for one stored invalid. */
    presets: (operationType) => rowsOf(
      'catalogue_processing',
      'presets',
      null,
      operationType === undefined ? {} : { operation_type: operationType },
      (values) => documented(PRESET, 'config', values),
    ),

    /** One preset, or null. */
    async preset(presetId) {
      if (!positive(presetId)) return null;
      const [preset] = await rowsOf('catalogue_processing', 'preset', `preset:${presetId}`, {}, (values) => documented(PRESET, 'config', values));
      return preset ?? null;
    },

    /**
     * What keyed creations made, by operation id, one snapshot: the presets
     * that still exist, in a bundle's order, and for an import its
     * `{ operation_type, imported, renamed }`.
     */
    createdPresets(operationIds) {
      return paged('catalogue_processing', 'created_presets', null, { operations: [...operationIds] }, () => {
        const byOperationId = new Map();
        let current;
        return {
          take(kind, values) {
            if (kind === KIND.CREATED_PRESETS) {
              const [, operationId, operationType, imported, renamed] = values;
              current = { batch: operationType === null ? null : { operation_type: operationType, imported, renamed }, presets: [] };
              byOperationId.set(operationId, current);
            } else if (kind === KIND.PRESET) current.presets.push(documented(PRESET, 'config', values));
            else return false;
            return true;
          },
          end: () => byOperationId,
        };
      });
    },

    /** Every Watermark scale map by name, or only the canonical one; `definition` is null for one stored invalid. */
    scaleMaps: ({ canonical = false } = {}) => rowsOf(
      'catalogue_processing', 'scale_maps', null, { canonical }, (values) => documented(SCALE_MAP, 'definition', values),
    ),

    /** The discovered Watermarks whose sources the last scan found, by path. */
    watermarks: () => rowsOf('catalogue_processing', 'watermarks', null, {}, (values) => rowOf(WATERMARK, values)),

    /** One Watermark, whatever is known of its source, or null. */
    async watermark(watermarkId) {
      if (!positive(watermarkId)) return null;
      const [watermark] = await rowsOf(
        'catalogue_processing', 'watermark', `watermark:${watermarkId}`, {}, (values) => rowOf(WATERMARK, values),
      );
      return watermark ?? null;
    },

    /** The id of the Watermark chosen as the default, or null. */
    defaultWatermark: async () => (
      await rowsOf('catalogue_processing', 'default_watermark', null, {}, (values) => values[1])
    )[0],
  });

  // Records whose last value is a text that further records may continue.
  function piecedTaker(take, end) {
    let pending = null;
    const settle = () => {
      if (pending) take(pending[0], pending);
      pending = null;
    };
    return {
      take(kind, values) {
        if (kind !== KIND.PIECE) {
          settle();
          pending = [...values];
        } else if (pending) {
          pending[pending.length - 1] += values[1];
        } else {
          return false;
        }
        return true;
      },
      end() {
        settle();
        return end();
      },
    };
  }

  // The choices of the log's filters, as they are told.
  function logChoices() {
    const told = { levels: [], kinds: [], subsystems: [] };
    return {
      told,
      take(of, [, filter, value]) {
        if (of !== KIND.LOG_CHOICE || !Object.hasOwn(told, `${filter}s`)) return false;
        told[`${filter}s`].push(value);
        return true;
      },
    };
  }

  const settings = Object.freeze({
    /**
     * Every stored setting and page default (`values`, by key), the default
     * asset categories in their order and, for `projectId`, what that project
     * has of its own: `{ id, options, scopes, preference }`, its page options
     * by page and option and its stored scopes by page.
     */
    application(projectId = null) {
      const subject = projectId === null ? null : projectSubject(projectId);
      return paged('catalogue_settings', 'application', subject, {}, () => {
        const values = new Map();
        const categories = [];
        const project = projectId === null ? null : { id: projectId, options: new Map(), scopes: new Map(), preference: undefined };
        return piecedTaker((kind, record) => {
          const [, first, second, third] = record;
          if (kind === KIND.SETTING) values.set(first, second);
          else if (kind === KIND.DEFAULT_CATEGORY) categories.push(rowOf(DEFAULT_CATEGORY, record));
          else if (kind === KIND.PROJECT_VALUE) {
            if (!project.options.has(first)) project.options.set(first, new Map());
            project.options.get(first).set(second, third);
          } else if (kind === KIND.PROJECT_SCOPE) project.scopes.set(first, second);
          else if (kind === KIND.PREFERENCE) {
            project.preference = { project_id: projectId, default_category_mode: first, default_category_id: second };
          } else throw new TypeError(`the settings read answered an unknown record of kind ${kind}`);
        }, () => ({ values, categories, project }));
      });
    },

    /**
     * The release notification settings as they are in effect, with each
     * channel's latest result (or null), the database generation they are of
     * and, as an example, when a release planned for tomorrow without a time is
     * scheduled in `timeZone`'s schedules: `{ settings, results, generation,
     * example: { plannedDate, scheduledAt } }`, the last null where that date
     * has no such time.
     */
    releaseNotifications(timeZone) {
      return paged('catalogue_settings', 'release_notifications', null, { time_zone: timeZone }, () => {
        const told = { settings: null, results: {}, generation: null, example: null };
        return {
          take(kind, [, first, second, ...rest]) {
            if (kind === KIND.NOTIFICATION_SETTINGS) {
              told.settings = JSON.parse(first);
              told.generation = second;
            } else if (kind === KIND.NOTIFICATION_RESULT) {
              const [result, state, code, nextRetryAt] = rest;
              told.results[first] = { at: second, kind: result, state, code, nextRetryAt };
            } else if (kind === KIND.NOTIFICATION_EXAMPLE) told.example = { plannedDate: first, scheduledAt: new Date(second) };
            else return false;
            return true;
          },
          end: () => told,
        };
      });
    },

    /**
     * The page of the application's log a request asks for, as it is now:
     * `{ total, page, pages, options, choices, records }`. Each filter
     * (`level`, `kind`, `subsystem`, `time`) and the `pageSize` is a text;
     * undefined asks for the saved default and '' for no filter, and one that
     * cannot be is the default as well. `options` are what is in effect,
     * `choices` the `levels`, `kinds` and `subsystems` a filter may name, and
     * `records` newest first, as they are stored.
     */
    logs({ level, kind, subsystem, time, pageSize, page } = {}) {
      return paged('catalogue_settings', 'logs', null, {
        level, kind, subsystem, time, page_size: pageSize, page,
      }, () => {
        const choices = logChoices();
        const told = { records: [], choices: choices.told };
        return {
          take(of, values) {
            if (of === KIND.LOG_PAGE) {
              const [, total, at, pages, ...options] = values;
              Object.assign(told, { total, page: at, pages, options: rowOf(LOG_OPTIONS, [of, ...options]) });
            } else if (of === KIND.LOG_RECORD) told.records.push(rowOf(LOG_RECORD, values));
            else return choices.take(of, values);
            return true;
          },
          end: () => told,
        };
      });
    },

    /** Its `choices` alone. */
    logChoices() {
      return paged('catalogue_settings', 'log_choices', null, {}, () => {
        const choices = logChoices();
        return { take: choices.take, end: () => choices.told };
      });
    },

    /**
     * Exports the records of the log that match (filters as for `logs`, but
     * one that cannot be is refused) as one UTF-8 text, made by Core from one
     * snapshot and passed on as it comes: `begin({ bytes, entries,
     * generatedAt })` once, then `write(chunk)` for each part, each awaited
     * before more is asked for, so the text is never held here. Resolves with
     * null once every declared byte was written, or, nothing having begun,
     * with the refusal: `{ code, field }`, `field` the filter it is about.
     * Once begun it is never begun again; `signal` ends it.
     */
    async exportLogs({ level, kind, subsystem, time }, { begin, write, signal = null }) {
      let begun = false;
      const taker = () => {
        let head = null;
        let refused = null;
        let received = 0;
        let parts = [];
        const inconsistent = (what) => new TypeError(`the export of the log is not consistent: ${what}`);
        return {
          record([of, ...values]) {
            if (of === KIND.LOG_EXPORT && head === null) {
              head = { bytes: values[0], entries: values[1], generatedAt: values[2] };
            } else if (of === KIND.LOG_EXPORT_REFUSED && head === null) {
              refused = { code: values[0], field: values[1] };
            } else if (of === KIND.LOG_EXPORT_CHUNK && head !== null) {
              // Every part but the last is whole, so none can be missing, or
              // come twice, without this or the end telling.
              const expected = Math.min(LOG_EXPORT_CHUNK_BYTES, head.bytes - received);
              const part = Buffer.from(values[0], 'base64');
              if (expected <= 0 || part.length !== expected || values[0].length !== Math.ceil(expected / 3) * 4) throw inconsistent('a part has another length');
              received += part.length;
              parts.push(part);
            } else throw inconsistent(`a record of kind ${of} is out of place`);
          },
          async drained() {
            if (head !== null && !begun) {
              begun = true;
              await begin(head);
            }
            const now = parts;
            parts = [];
            for (const part of now) await write(part);
          },
          end() {
            if (refused === null && (head === null || received !== head.bytes)) throw inconsistent('it ended early');
            return refused;
          },
        };
      };
      try {
        return await channelOf().readPaged('catalogue_settings', {
          read: 'log_export', query: { level, kind, subsystem, time },
        }, taker, { repeatable: () => !begun, signal });
      } catch (err) {
        throw begun || signal?.aborted ? err : presented(err);
      }
    },

    /** The stored record of the generated-image rebuild, or undefined. */
    imageRebuild() {
      return paged('catalogue_settings', 'image_rebuild', null, {}, () => {
        let stored;
        return piecedTaker((_, [, , record]) => { stored = record; }, () => stored);
      });
    },
  });

  // Books, each with the Chapters told after it.
  function shelfTaker(finish) {
    const shelf = [];
    return {
      take(kind, values) {
        if (kind === KIND.BOOK) shelf.push({ book: rowOf(BOOK, values), chapters: [] });
        else if (kind === KIND.CHAPTER) shelf.at(-1).chapters.push(rowOf(CHAPTER, values));
        else return false;
        return true;
      },
      end: () => finish(shelf),
    };
  }

  const books = Object.freeze({
    /** Every Book in the shelf's order. */
    list: () => rowsOf('catalogue_books', 'books', null, {}, (values) => rowOf(BOOK, values)),

    /** Every Book with its Chapters in theirs: `[{ book, chapters }]`. */
    withChapters: () => paged('catalogue_books', 'books', null, { chapters: true }, () => shelfTaker((shelf) => shelf)),

    /** One Book, or null. */
    async find(bookId) {
      if (!positive(bookId)) return null;
      return (await rowsOf('catalogue_books', 'book', `book:${bookId}`, {}, (values) => rowOf(BOOK, values)))[0] ?? null;
    },

    /** The Chapters of a Book in their own order, or null without the Book. */
    async chaptersOf(bookId) {
      if (!positive(bookId)) return null;
      return paged('catalogue_books', 'book', `book:${bookId}`, { chapters: true }, () => shelfTaker(([found]) => found?.chapters ?? null));
    },

    /** One Chapter with its Book, each null when there is none. */
    async chapter(chapterId) {
      if (!positive(chapterId)) return { chapter: null, book: null };
      return paged('catalogue_books', 'chapter', `chapter:${chapterId}`, {}, () => {
        const found = { chapter: null, book: null };
        return {
          take(kind, values) {
            if (kind === KIND.CHAPTER) found.chapter = rowOf(CHAPTER, values);
            else if (kind === KIND.BOOK) found.book = rowOf(BOOK, values);
            else return false;
            return true;
          },
          end: () => found,
        };
      });
    },

    /**
     * One Book and everything in it, in order, one snapshot: `{ book,
     * entries, unplaced }`, `book` null when there is none. An entry is
     * `{ type, id, sort_order, chapter, pages }`: its Chapter with its Pages,
     * or its Page alone in `pages`, as far as they exist. A Page is without
     * its text. `unplaced` counts the Book's Chapters and Pages no entry has.
     */
    async contents(bookId) {
      if (!positive(bookId)) return { book: null, entries: [], unplaced: 0 };
      return paged('catalogue_books', 'contents', `book:${bookId}`, {}, () => {
        const found = { book: null, entries: [], unplaced: 0 };
        return {
          take(kind, values) {
            if (kind === KIND.BOOK) found.book = rowOf(BOOK, values);
            else if (kind === KIND.ENTRY) found.entries.push(rowOf(ENTRY, values, { chapter: null, pages: [] }));
            else if (kind === KIND.CHAPTER) found.entries.at(-1).chapter = rowOf(CHAPTER, values);
            else if (kind === KIND.PAGE) found.entries.at(-1).pages.push(rowOf(PAGE, values));
            else if (kind === KIND.UNPLACED) [, found.unplaced] = values;
            else return false;
            return true;
          },
          end: () => found,
        };
      });
    },

    /**
     * The texts of those of `pageIds` the Book holds, by Page id. A text has
     * no small bound, so many are taken in several reads, each far below what
     * one may hold; what one Page says does not depend on another.
     */
    async pageTexts(bookId, pageIds) {
      const pages = positive(bookId) ? idsOf(pageIds) : [];
      const texts = new Map();
      for (let at = 0; at < pages.length; at += TEXTS_PER_READ) {
        const asked = { pages: pages.slice(at, at + TEXTS_PER_READ) };
        // eslint-disable-next-line no-await-in-loop
        await rowsOf('catalogue_books', 'page_texts', `book:${bookId}`, asked, ([, id, text]) => { texts.set(id, text); });
      }
      return texts;
    },

    /**
     * The cover of each of `bookIds` that exists, by Book id: `{ assetId,
     * managedAssetId, asset }`, one of the ids or neither, and the asset as
     * it is recorded. Many are taken in several reads; what one Book has does
     * not depend on another.
     */
    async covers(bookIds) {
      const books = idsOf(bookIds);
      const covers = new Map();
      for (let at = 0; at < books.length; at += COVERS_PER_READ) {
        const asked = { books: books.slice(at, at + COVERS_PER_READ) };
        // eslint-disable-next-line no-await-in-loop
        await rowsOf('catalogue_books', 'covers', null, asked, ([, bookId, assetId, managedAssetId, ...asset]) => {
          covers.set(bookId, {
            assetId, managedAssetId, asset: assetId === null ? null : rowOf(COVER_ASSET, [null, ...asset], { id: assetId }),
          });
        });
      }
      return covers;
    },

    /** The Books whose cover is the asset, in the shelf's order. */
    async coveredBy(assetId) {
      if (!positive(assetId)) return [];
      return rowsOf('catalogue_books', 'covered', `asset:${assetId}`, {}, (values) => rowOf(BOOK, values));
    },

    /** A managed image as it is recorded, or null. */
    async managedImage(id) {
      return (await rowsOf('catalogue_books', 'managed', null, { id }, (values) => rowOf(MANAGED_IMAGE, values)))[0] ?? null;
    },

    /**
     * What a locator of a cover names: null without its project, else `{ asset,
     * refusal }`, the id of the asset it finds and the code of why that cannot
     * be a cover, or null.
     */
    async coverLink(slug, relativePath) {
      const asked = { slug: String(slug).toWellFormed(), path: String(relativePath).toWellFormed() };
      return (await rowsOf('catalogue_books', 'link', null, asked, ([, asset, refusal]) => ({ asset, refusal })))[0] ?? null;
    },

    /** What a Book previews, its own settings or the defaults: `{ mode, randomCount, selectedPageIds }`; null without the Book. */
    async previews(bookId) {
      if (!positive(bookId)) return null;
      return paged('catalogue_books', 'previews', `book:${bookId}`, {}, () => {
        let previews = null;
        return {
          take(kind, values) {
            if (kind === KIND.PREVIEW) previews = { mode: values[1], randomCount: values[2], selectedPageIds: [] };
            else if (kind === KIND.PREVIEW_PAGE) previews.selectedPageIds.push(values[1]);
            else return false;
            return true;
          },
          end: () => previews,
        };
      });
    },

    /**
     * Everything an archive holds of those of `bookIds` that exist, in the
     * shelf's order and one snapshot: `{ existing, books, damage }`. A Book is
     * `{ id, title, createdAt, updatedAt, chapters, entries, preview,
     * selectedPageIds, cover }`, each of its `entries` `{ type, id, pages }`
     * and each Page and revision with the locators of what it is connected
     * to. `damage` tells what is wrong with the last Book told, which ended
     * the read, and is else null.
     */
    exported(bookIds) {
      return paged('catalogue_book_export', 'books', null, { books: [...bookIds] }, () => {
        const told = { existing: 0, books: [], damage: null };
        let book;
        let chapters;
        // The Page or revision told last, which connections are of.
        let connected;
        let page;
        const connections = () => ({ projects: [], assets: [], unresolvedProjectCount: 0, unresolvedAssetCount: 0 });
        const project = (slug, title, projectType) => ({ slug, title, projectType });
        const asset = ([relativePath, filename, extension, mimeType, ...of]) => ({
          project: project(...of), relativePath, filename, extension, mimeType,
        });
        const take = {
          [EXPORTED.EXISTING]: ([existing]) => { told.existing = existing; },
          [EXPORTED.BOOK]: ([id, title, createdAt, updatedAt]) => {
            chapters = [];
            book = { id, title, createdAt, updatedAt, chapters, entries: [], preview: null, selectedPageIds: [], cover: null };
            told.books.push(book);
          },
          [EXPORTED.CHAPTER]: ([id, title, createdAt, updatedAt]) => { chapters.push({ id, title, createdAt, updatedAt }); },
          [EXPORTED.ENTRY]: ([type, id]) => { book.entries.push({ type, id, pages: [] }); },
          [EXPORTED.PAGE]: ([id, title, content, createdAt, updatedAt]) => {
            connected = connections();
            page = { id, title, content, createdAt, updatedAt, associations: connected, revisions: [] };
            book.entries.at(-1).pages.push(page);
          },
          [EXPORTED.REVISION]: ([title, content, sourceUpdatedAt, createdAt]) => {
            connected = connections();
            page.revisions.push({ title, content, sourceUpdatedAt, createdAt, associations: connected });
          },
          [EXPORTED.PROJECT]: (values) => { connected.projects.push(project(...values)); },
          [EXPORTED.ASSET]: (values) => { connected.assets.push(asset(values)); },
          [EXPORTED.GONE]: ([projects, assets]) => {
            connected.unresolvedProjectCount = projects;
            connected.unresolvedAssetCount = assets;
          },
          [EXPORTED.PREVIEW]: ([mode, randomCount]) => { book.preview = { mode, randomCount }; },
          [EXPORTED.CHOSEN]: ([id]) => { book.selectedPageIds.push(id); },
          [EXPORTED.COVER]: ([managedAssetId, managedMimeType, assetId, projectId, sizeBytes, modifiedAt, isPresent, ...located]) => {
            book.cover = {
              managedAssetId, managedMimeType, assetId, projectId, sizeBytes, modifiedAt, isPresent, locator: asset(located),
            };
          },
          [EXPORTED.DAMAGE]: ([damage]) => { told.damage = damage; },
        };
        return {
          take(kind, [, ...values]) {
            if (!Object.hasOwn(take, kind)) return false;
            take[kind](values);
            return true;
          },
          end: () => told,
        };
      });
    },
  });

  // A Page as it was read, without its text if that was not asked for.
  function noteOf(values, texts) {
    const note = rowOf(NOTE, values);
    if (!texts) delete note.content;
    return note;
  }

  // A read about something that may not exist: null then, else what `end` gives.
  function foundTaker({ take, end }) {
    let found = false;
    return {
      take(kind, values) {
        if (kind !== KIND.FOUND) return take(kind, values);
        found = true;
        return true;
      },
      end: () => (found ? end() : null),
    };
  }

  const noteSubject = (id) => `note:${id}`;
  const parentSubject = ({ bookId = null, chapterId = null }) => {
    if (positive(chapterId)) return `chapter:${chapterId}`;
    return positive(bookId) ? `book:${bookId}` : null;
  };

  const notes = Object.freeze({
    /** One Page with its text, `projectIds` and `assetIds`, or null. */
    async find(noteId) {
      if (!positive(noteId)) return null;
      return paged('catalogue_notes', 'note', noteSubject(noteId), {}, () => {
        let note = null;
        return {
          take(kind, values) {
            if (kind === KIND.NOTE) note = { ...noteOf(values, true), projectIds: [], assetIds: [] };
            else if (kind === KIND.NOTE_PROJECT) note.projectIds.push(values[1]);
            else if (kind === KIND.NOTE_ASSET) note.assetIds.push(values[1]);
            else return false;
            return true;
          },
          end: () => note,
        };
      });
    },

    /** Every Page in the order of the shelf. */
    list: ({ texts = false } = {}) => rowsOf('catalogue_notes', 'notes', null, { texts }, (values) => noteOf(values, texts)),

    /**
     * The Pages of a Chapter (`chapterId`) or directly in a Book (`bookId`)
     * in their order, or with `within` all of the Book and its Chapters by
     * id; null when there is no such parent.
     */
    async of(parent, { texts = false, within = false } = {}) {
      const subject = parentSubject(parent);
      if (subject === null) return null;
      return paged('catalogue_notes', 'notes', subject, { texts, within }, () => {
        const rows = [];
        return foundTaker({ take: (kind, values) => kind === KIND.NOTE && rows.push(noteOf(values, texts)) > 0, end: () => rows });
      });
    },

    /**
     * What a Book holds, as its order is submitted: `{ hierarchy, damage }`,
     * each entry a Page or a Chapter with the ids of its `pages`; `damage`
     * tells why there is none. Null without the Book.
     */
    async hierarchy(bookId) {
      if (!positive(bookId)) return null;
      return paged('catalogue_notes', 'hierarchy', `book:${bookId}`, {}, () => {
        const hierarchy = [];
        let damage = null;
        return foundTaker({
          take(kind, values) {
            if (kind === KIND.DAMAGE) [, damage] = values;
            else if (kind !== KIND.PLACE) return false;
            else if (values[1] === 'inner') hierarchy.at(-1).pages.push(values[2]);
            else hierarchy.push(values[1] === 'chapter' ? { type: 'chapter', id: values[2], pages: [] } : { type: 'page', id: values[2] });
            return true;
          },
          end: () => ({ hierarchy: damage === null ? hierarchy : null, damage }),
        });
      });
    },

    /**
     * The notes related to a project in its own order, each once, with
     * whether it is connected to the project itself (`projectLinked`) and to
     * which of its assets (`assetIds`); null without the project.
     */
    async related(projectId, { texts = false } = {}) {
      if (!positive(projectId)) return null;
      return paged('catalogue_notes', 'related', projectSubject(projectId), { texts }, () => {
        const rows = [];
        return foundTaker({
          take(kind, values) {
            if (kind === KIND.NOTE) rows.push({ ...noteOf(values, texts), projectLinked: false, assetIds: [] });
            else if (kind === KIND.LINKED) rows.at(-1).projectLinked = values[1] === 1;
            else if (kind === KIND.NOTE_ASSET) rows.at(-1).assetIds.push(values[1]);
            else return false;
            return true;
          },
          end: () => rows,
        });
      });
    },

    /** A Page's revisions, newest first, as `{ id, created_at }`; null without the Page. */
    async revisions(noteId) {
      if (!positive(noteId)) return null;
      return paged('catalogue_notes', 'revisions', noteSubject(noteId), {}, () => {
        const rows = [];
        return foundTaker({ take: (kind, values) => kind === KIND.REVISION && rows.push(rowOf(REVISION, values)) > 0, end: () => rows });
      });
    },

    /**
     * One revision of a Page: `{ revision }`, null when the Page has none of
     * that id; null without the Page. It has the ids it was connected to and
     * which of them are gone (`missingProjectIds`, `missingAssetIds`);
     * `readable` is false when they cannot be read.
     */
    async revision(noteId, revisionId) {
      if (!positive(noteId)) return null;
      if (!positive(revisionId)) return { revision: null };
      return paged('catalogue_notes', 'revision', noteSubject(noteId), { revision: revisionId }, () => {
        let revision = null;
        const connected = (ids, missing, [, id, exists]) => {
          revision[ids].push(id);
          if (exists === 0) revision[missing].push(id);
        };
        return foundTaker({
          take(kind, values) {
            if (kind === KIND.REVISION_TEXT) {
              revision = rowOf(REVISION_TEXT, values, { projectIds: [], assetIds: [], missingProjectIds: [], missingAssetIds: [] });
              revision.readable = revision.readable === 1;
            } else if (kind === KIND.NOTE_PROJECT) connected('projectIds', 'missingProjectIds', values);
            else if (kind === KIND.NOTE_ASSET) connected('assetIds', 'missingAssetIds', values);
            else return false;
            return true;
          },
          end: () => ({ revision }),
        });
      });
    },

    /** The Pages keyed creations made that still exist, by operation id, without their texts. */
    created(operationIds) {
      return paged('catalogue_notes', 'created', null, { operations: [...operationIds] }, () => {
        const byOperationId = new Map();
        let operationId;
        let note;
        return {
          take(kind, values) {
            if (kind === KIND.CREATED_BY) [, operationId] = values;
            else if (kind === KIND.NOTE) {
              note = { ...noteOf(values, false), projectIds: [], assetIds: [] };
              byOperationId.set(operationId, note);
            } else if (kind === KIND.NOTE_PROJECT) note.projectIds.push(values[1]);
            else if (kind === KIND.NOTE_ASSET) note.assetIds.push(values[1]);
            else return false;
            return true;
          },
          end: () => byOperationId,
        };
      });
    },

    /**
     * One deletion of a Page, if it is `ownerKey`'s and that is the
     * requester: `{ deletionId, noteId, bookId, chapterId, createdAt,
     * expiresAt, restoredAt, status, refusal }`, `refusal` why it cannot be
     * undone; else null.
     */
    async deletion(deletionId, ownerKey) {
      const asked = { deletion: deletionId, owner_key: ownerKey };
      const [found] = await rowsOf('catalogue_notes', 'deletion', null, asked, (values) => rowOf(DELETION, values));
      return found ?? null;
    },

    /** The requester's deletions out of one parent that can be undone, newest first, each with its `title`: one more than are shown if there are more. */
    deletions: (ownerKey, parent) => rowsOf(
      'catalogue_notes', 'deletions', parentSubject(parent), { owner_key: ownerKey }, (values) => rowOf(DELETION, values),
    ),
  });

  return Object.freeze({ tags, options, settings, processing, books, notes,
    projects, assets, library, releases, picker,
  });
}
