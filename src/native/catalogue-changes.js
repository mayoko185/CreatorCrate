/**
 * Changes of the catalogue that concern the application database alone:
 * archiving a project, the tag catalogue, the tags of projects and assets,
 * the Project option catalogues, the settings, saved page defaults and default
 * asset categories, the processing presets, the Watermark names, default and
 * scale maps, the Books, Chapters and Pages of the Notes, their orders,
 * revisions and deletion, what a Book previews, its cover as far as no file
 * decides it, the primary image of a project likewise, the removal of the records
 * of a project's missing assets, the import of whole Books that brings no cover
 * of its own (managed-cover-client.js), the releases with their assets,
 * platforms, schedule and publication, the release signatures, the Social
 * Preparation settings, the preferences of release notifications, the clearing
 * of the application's log, and the
 * keyed creation of a tag, an option, a default
 * category, a preset, an imported bundle of presets, a Book, a Chapter, a
 * Page, a release, a signature or a preparation attempt. A thin client of CreatorCrate Core, which alone decides
 * and writes them
 * (native/creatorcrate-native/src/changes.rs); there is no other
 * implementation to fall back to.
 *
 * Each change is one `catalogue_change` job, submitted and authorized under
 * the calling web request's own authority and CSRF evidence, delivered
 * without any project coordination (it holds up nothing) and followed to its
 * retained outcome.
 *
 * Every failure tells what it established. A job Core never authorized did
 * nothing; once authorized, only its retained outcome tells what it did, and
 * a lost, missing or uncertain outcome is reported as unknown, never as
 * failed. Nothing here asks for a change again.
 */
import { nativeJobChannel } from './job-delivery.js';
import { refusesAuthority } from './request-authority.js';
import { effectiveTimeZone } from '../util/date.js';

export const CHANGE_JOB_KIND = 'catalogue_change';
export const CHANGE_JOB_GRANT = 'catalogue-change';
// Core decides one in a few milliseconds.
const POLL_MS = 3;

/** Core refused the change and wrote nothing: its stable `code` and any messages by field. */
export class CatalogueChangeRefusal extends Error {
  constructor(operation, code, fields = null) {
    super(`The catalogue change "${operation}" was refused: ${code}.`);
    this.name = 'CatalogueChangeRefusal';
    this.operation = operation;
    this.code = code;
    this.fields = fields;
  }
}

/**
 * A change without an answer. `disposition` is `not_performed` (nothing was
 * written) or `uncertain` (what it did is unknown); `status` and `message` are
 * for the page that asked: unavailable while Core could not be asked, an
 * internal error once Core was asked and could not write (`failed`).
 */
export class CatalogueChangeError extends Error {
  constructor(disposition, { cause, busy = false, failed = false } = {}) {
    const uncertain = disposition === 'uncertain';
    super(uncertain
      ? 'The change could not be confirmed. Check whether it was saved before trying again.'
      : `${busy ? 'CreatorCrate is busy.' : 'The change could not be made right now.'} Nothing was changed. Try again in a moment.`,
    cause === undefined ? undefined : { cause });
    this.name = 'CatalogueChangeError';
    this.disposition = disposition;
    this.busy = busy;
    this.failed = failed;
    this.status = uncertain || failed ? 500 : 503;
    this.expose = true;
  }
}

/** Submitted text as Core reads it: UTF-8 has no form for an unpaired surrogate. */
export const wellFormed = (value) => String(value).toWellFormed();

// A submitted form value: a text, a list of texts, or null for any other form,
// which no option or setting has. A number is the text a form would send.
function submitted(value) {
  if (typeof value === 'string' || typeof value === 'number') return wellFormed(value);
  return Array.isArray(value) && value.every((item) => typeof item === 'string') ? value.map(wellFormed) : null;
}

// A submitted document as its JSON text, which keeps what no other form of it
// would: Core reads it by its tokens. What has no JSON form is no document.
const json = (value) => JSON.stringify(value) ?? 'null';

// A submitted title; undefined was not submitted, and null is no text.
export const titled = (title) => {
  if (title === undefined) return {};
  return { title: typeof title === 'string' ? wellFormed(title) : null };
};

// A Page's submitted text, likewise.
const written = (content) => {
  if (content === undefined) return {};
  return { content: typeof content === 'string' ? wellFormed(content) : null };
};

// Submitted ids, likewise; Core tells what is no list of ids.
const connected = (name, ids) => {
  if (ids === undefined) return {};
  return { [name]: Array.isArray(ids) ? ids : null };
};

const containerOf = ({ bookId, chapterId }) => (chapterId === undefined ? { book: bookId } : { chapter: chapterId });

// A Book's hierarchy, one place after another.
const placesOf = (hierarchy) => hierarchy.flatMap(({ type, id, pages = [] }) => (
  type === 'chapter' ? [{ chapter: id }, ...pages.map((page) => ({ inner: page }))] : [{ page: id }]
));

// Submitted preview settings, likewise.
const previewsOf = ({ mode, randomCount, selectedPageIds }) => ({
  mode, random_count: randomCount, pages: Array.isArray(selectedPageIds) ? selectedPageIds : null,
});

// What a cover is made from, as the application names it, or null.
export const coverSourceOf = (source) => {
  if (source === null) return null;
  return source.kind === 'project_asset' ? { asset: source.id } : { managed: wellFormed(source.id) };
};

// A submitted text of a release: null is none, and any other form no text,
// which Core tells apart from a member that was not submitted.
const stated = (value) => {
  if (value === undefined || value === null) return value;
  return typeof value === 'string' ? wellFormed(value) : false;
};

const everySubmitted = (values) => Object.fromEntries(
  Object.entries(values).filter(([, value]) => value !== undefined).map(([name, value]) => [name, submitted(value)]),
);

/**
 * @param {object} opts
 * @param {object} [opts.connection] - the hosted worker connection
 * @param {() => object} [opts.channel] - its job channel (for tests)
 */
export function createCatalogueChanges({ connection = null, channel: given = null, pollMs = POLL_MS } = {}) {
  if (!connection && !given) throw new TypeError('createCatalogueChanges requires the hosted worker connection.');
  const channelOf = () => (given ? given() : nativeJobChannel(connection));

  // Delivers one job with `specification`; resolves with its retained summary.
  async function deliver(specification, creation) {
    const channel = channelOf();
    const notPerformed = (cause) => {
      if (refusesAuthority(cause)) return cause;
      return new CatalogueChangeError('not_performed', { cause, busy: cause?.code === 'native_busy' });
    };
    let held;
    try {
      held = channel.reserve(null);
    } catch (err) {
      throw notPerformed(err);
    }
    const delivery = { cancelRequested: false, authorizing: null, authorized: false, refusal: undefined, release: true };
    try {
      let jobId;
      try {
        jobId = await channel.admit(null, { kind: CHANGE_JOB_KIND, project: CHANGE_JOB_GRANT });
      } catch (err) {
        // A lost admission authorized nothing: without its specification the job never runs.
        throw notPerformed(err);
      }
      let summary;
      try {
        summary = await channel.follow(delivery, {
          projectId: null,
          jobId,
          projectOperationCoordinator: null,
          prepare: async () => ({ text: JSON.stringify(specification), paths: 0, ...(creation ? { creation } : {}) }),
          registration: null,
          pollMs,
          consume: (reply) => reply.result?.[CHANGE_JOB_KIND] ?? null,
        });
      } catch (err) {
        throw delivery.authorized ? new CatalogueChangeError('uncertain', { cause: err }) : notPerformed(err);
      }
      if (!delivery.authorized) throw notPerformed(delivery.refusal);
      if (summary === null || summary.operation !== specification.operation) throw new CatalogueChangeError('uncertain');
      return summary;
    } finally {
      held.release();
    }
  }

  // What an unkeyed change applied.
  async function change(operation, members) {
    const { outcome, refusal, fields, applied, failure } = await deliver({ operation, ...members });
    switch (outcome) {
      case 'committed': return applied;
      case 'refused': throw new CatalogueChangeRefusal(operation, refusal, fields);
      case 'uncertain': throw new CatalogueChangeError('uncertain', { cause: new Error(failure ?? 'uncertain') });
      default: throw new CatalogueChangeError('not_performed', { cause: new Error(failure ?? outcome), failed: true });
    }
  }

  // One that may make queued notifications stale, which Core cancels with it:
  // their schedules are told apart under the application's zone name.
  const scheduling = (operation, members) => change(operation, { ...members, time_zone: effectiveTimeZone() });

  return Object.freeze({
    /** The archived project: `{ id, status, project_type, archived_at }`. Its directory is never touched. */
    archiveProject: async (project) => (await scheduling('archive_project', { project })).project,

    /** The tag of that name, created only if there is none: `{ tag, created }`. */
    async ensureTag(name) {
      const { tag, changed } = await change('ensure_tag', { name: wellFormed(name) });
      return { tag, created: changed };
    },

    /** The renamed tag, and whether its shown name changed. */
    renameTag: (tag, name) => change('rename_tag', { tag, name: wellFormed(name) }),

    async deleteTag(tag) { await change('delete_tag', { tag }); },

    /** Gives the project exactly `tags` (distinct ids): `{ project_id, assigned, removed }`. */
    replaceProjectTags: (project, tags) => change('replace_project_tags', { project, tags }),

    /** Likewise the project's asset, if its stored set is still the one `reviewed` witnesses. */
    replaceAssetTags: (project, asset, tags, reviewed) => change('replace_asset_tags', { project, asset, tags, reviewed }),

    recolorOption: async (catalogue, value, color) => (
      await change('recolor_option', { catalogue, value: wellFormed(value), color: wellFormed(color) })
    ).option,

    async reorderOptions(catalogue, values) {
      await change('reorder_options', { catalogue, values: values.map(wellFormed) });
    },

    /** Deletes an option, moving the projects that use it to `replacement`; how many moved. */
    async deleteOption(catalogue, value, replacement) {
      const members = { catalogue, value: wellFormed(value) };
      if (replacement !== undefined) members.replacement = wellFormed(replacement);
      return (await change('delete_option', members)).count;
    },

    /**
     * Saves every option of a page's defaults, by name: for a page whose
     * writes are fenced, only from the generation `expected`; for a page a
     * project may have its own of, those of `scope` for `project`'s use.
     * `{ generation, changed }`.
     */
    savePageDefaults: (page, values, { expected, project, scope } = {}) => change('save_page_defaults', {
      page, values: everySubmitted(values), expected, project, scope,
    }),

    /** Deletes a page's saved defaults, or `project`'s own: `{ generation, deleted, changed, previous_scope }`. */
    resetPageDefaults: (page, { expected, project } = {}) => change('reset_page_defaults', { page, expected, project }),

    /** Has `project` use the defaults of `scope` for a page: `{ previous_scope, active_scope }`. */
    activatePageScope: (page, project, scope) => change('activate_page_scope', { page, project, scope }),

    /**
     * The complete Settings save, one transaction with the rebuild of
     * generated images it makes necessary: `{ changed, rebuild_queued }`.
     * What is undefined was not submitted; `rebuilds` tells whether this
     * installation makes such images.
     */
    saveSettings: ({ pages, images, clockFormat, noteRevisions, rebuilds }) => change('save_settings', {
      pages: Object.fromEntries(Object.entries(pages).map(([page, values]) => [page, everySubmitted(values)])),
      images: images && everySubmitted(images),
      clock_format: clockFormat === undefined ? undefined : submitted(clockFormat),
      note_revisions: noteRevisions === undefined ? undefined : submitted(noteRevisions),
      rebuilds,
    }),

    /** `{ changed, created_tag }`: turning it on makes sure its tag exists. */
    setNsfwFilter: (enabled) => change('set_nsfw_filter', { enabled }),

    /** Stores the Windows folder, or with null that there is none; whether that changed it. */
    setOpenLocally: async (folder) => (
      await change('set_open_locally', folder === null ? {} : { folder: wellFormed(folder) })
    ).changed,

    setBrowserDefault: async (value) => (await change('set_browser_default', { value: wellFormed(value) })).changed,

    setPreviewCategory: async (value) => (await change('set_preview_category', { value: wellFormed(value) })).changed,

    /** Applied only while the category still has the details of `reviewed`. */
    async editDefaultCategory(category, { displayName, directorySlug }, reviewed) {
      await change('edit_default_category', {
        category,
        display_name: wellFormed(displayName),
        directory_slug: wellFormed(directorySlug),
        reviewed: { display_name: wellFormed(reviewed.displayName), directory_slug: wellFormed(reviewed.directorySlug) },
      });
    },

    async enableDefaultCategory(category, enabled) { await change('enable_default_category', { category, enabled }); },

    async reorderDefaultCategories(categories) { await change('reorder_default_categories', { categories }); },

    /** The deleted category and which settings named it: `{ category, browser_default, preview_category }`. */
    deleteDefaultCategory: (category) => change('delete_default_category', { category }),

    /** Has every generated image made again under the image policy in effect. */
    async queueImageRebuild() { await change('queue_image_rebuild', {}); },

    /**
     * Removes every record of the application's log and leaves the one that
     * says so, both or neither: how many there were.
     */
    clearLogs: async () => (await change('clear_logs', {})).count,

    /** `{ preset: { id, operation_type, display_name }, changed }`, here and below. */
    renamePreset: (preset, name) => change('rename_preset', { preset, name: wellFormed(name) }),

    replacePreset: (preset, config) => change('replace_preset', { preset, config: json(config) }),

    deletePreset: (preset) => change('delete_preset', { preset }),

    /** `{ scale_map: { id, entries }, changed }`, here and below. */
    addScaleMap: (name, definition) => change('add_scale_map', { name: wellFormed(name), definition: json(definition) }),

    async renameScaleMap(map, name) { await change('rename_scale_map', { map, name: wellFormed(name) }); },

    /** Replaces the definition of the scale map `map`, or of the canonical one. */
    replaceScaleMap: (definition, map) => change('replace_scale_map', { map, definition: json(definition) }),

    async deleteScaleMap(map) { await change('delete_scale_map', { map }); },

    async renameWatermark(watermark, name) { await change('rename_watermark', { watermark, name: wellFormed(name) }); },

    /** Chooses the default Watermark, or with null none; whether that is another choice. */
    chooseWatermark: async (watermark) => (
      await change('choose_watermark', watermark === null ? {} : { watermark })
    ).changed,

    /** `{ record, changed }`: the saved Book, and whether its title is another; without a title it keeps its own. */
    updateBook: (book, title) => change('update_book', { book, ...titled(title) }),

    /** `{ count, changed }`, for every order here and below. */
    reorderBooks: (books) => change('reorder_books', { books }),

    /** `{ record, changed }`: the Book as it was. */
    deleteBook: (book) => change('delete_book', { book }),

    updateChapter: (chapter, title) => change('update_chapter', { chapter, ...titled(title) }),

    reorderChapters: (book, chapters) => change('reorder_chapters', { book, chapters }),

    deleteChapter: (chapter) => change('delete_chapter', { chapter }),

    /** Orders everything a Book holds directly, each `{ type, id }`. */
    reorderBookContents: (book, items) => change('reorder_contents', { book, items: items.map(({ type, id }) => ({ [type]: id })) }),

    /**
     * Saves what is given of a Page: `{ record, changed }`, the Page without
     * its text. What is undefined keeps its value; without a difference
     * nothing is written.
     */
    updatePage: (page, { title, content, projectIds, assetIds }) => change('update_page', {
      page, ...titled(title), ...written(content), ...connected('projects', projectIds), ...connected('assets', assetIds),
    }),

    /** Likewise, as its revision `revision` has it. */
    restorePageRevision: (page, revision) => change('restore_revision', { page, revision }),

    /** Moves a Page to the end of a Book (`{ bookId }`) or a Chapter (`{ chapterId }`): `{ record, from }`. */
    movePage: (page, to) => change('move_page', { page, to: containerOf(to) }),

    /** Orders the Pages of a Chapter, or those directly in a Book. */
    reorderPages: (of, pages) => change('reorder_pages', { of: containerOf(of), pages }),

    /** Gives everything in a Book the order `target`, made from `expected`; whether that is another. */
    reorderBookHierarchy: async (book, expected, target) => (
      await change('reorder_hierarchy', { book, expected: placesOf(expected), target: placesOf(target) })
    ).changed,

    /** Orders the notes related to a project, for that project alone. */
    reorderRelatedNotes: (project, expected, notes) => change('reorder_related', { project, expected, notes }),

    /**
     * Deletes a Page: `{ record, created_at, expires_at }`, the Page as it
     * was. With `undo` (`{ deletionId, ownerKey }`, the requester's own) it
     * can be undone until `expires_at`, or is not deleted.
     */
    deletePage: (page, undo = null) => change('delete_page', {
      page, ...(undo === null ? {} : { deletion: undo.deletionId, owner_key: undo.ownerKey }),
    }),

    /**
     * Undoes a deletion of the requester, exactly the one its token was
     * verified for: `{ page_id, book_id, chapter_id, restored_at }`.
     */
    undoPageDeletion: ({ deletionId, ownerKey, noteId, expiresAt }) => change('undo_deletion', {
      deletion: deletionId, owner_key: ownerKey, page: noteId, expires_at: expiresAt,
    }),

    /** Gives a Book exactly these preview settings: `{ mode, randomCount, selectedPageIds }`. */
    async replaceBookPreviews(book, settings) { await change('replace_previews', { book, previews: previewsOf(settings) }); },

    /** With them the navigation every Book shows; both or neither. */
    async saveBookDefaults(book, navigation, settings) {
      await change('save_book_defaults', { book, navigation: submitted(navigation), previews: previewsOf(settings) });
    },

    /**
     * Makes an asset recorded as an image a Book's cover: `{ changed,
     * project_id }`. With `expected` (`{ kind, id }` or null) only while
     * the Book has that cover or none.
     */
    selectBookCover: (book, asset, { expected } = {}) => change('select_cover', {
      book, asset, ...(expected === undefined ? {} : { expected: coverSourceOf(expected) }),
    }),

    /** Leaves a Book that has the cover `expected` without one; nothing of a managed image is deleted. */
    clearBookCover: (book, expected) => change('clear_cover', { book, expected: coverSourceOf(expected) }),

    /**
     * Makes an asset recorded as an image its project's primary image,
     * chosen by hand; whether that is another selection: `{ changed,
     * project_id }`.
     */
    selectPrimaryImage: (project, asset) => change('select_primary_image', { project, asset }),

    /** Leaves a project whose primary image is `asset` without one; the asset stays. */
    clearPrimaryImage: (project, asset) => change('clear_primary_image', { project, asset }),

    /**
     * Removes the records of the project's missing assets: `{ removed,
     * published }`, those removed and those a published release kept, each
     * `{ count, ids }` (asset-action-client.js).
     */
    removeMissingAssets: (project) => change('remove_missing_assets', { project }),

    /**
     * Creates every Book of a plan (book-import-database-service.js) or none:
     * `{ books, unresolved }`, each Book `[id, suffix, first Chapter's id,
     * first Page's id]` in the plan's order, and one bit for each
     * association of the plan in its order, base64.
     */
    importBooks: (books) => change('import_books', { books }),

    /**
     * Saves the fields of a release that are submitted (null for none) and,
     * with `platforms`, exactly which it is for. With `expectedLink` only
     * while that is its stored link. Here and below, what Core tells of a
     * release: `{ release, changed, rescheduled, previous, platforms,
     * asset_count }`, `release` as it is now, `rescheduled` whether its
     * dates are others, and `previous` its schedule before.
     */
    updateRelease: (release, {
      title, description, notes, plannedDate, plannedTime, publishedDate, link, expectedLink, platforms,
    }) => scheduling('update_release', {
      release,
      title: stated(title),
      description: stated(description),
      notes: stated(notes),
      planned_date: stated(plannedDate),
      planned_time: stated(plannedTime),
      published_date: stated(publishedDate),
      link: stated(link),
      expected_link: stated(expectedLink),
      platforms: platforms === undefined ? undefined : submitted(platforms) ?? false,
    }),

    archiveRelease: (release) => scheduling('archive_release', { release }),

    /** The release as it was. */
    deleteRelease: (release) => change('delete_release', { release }),

    /** Gives an unpublished release the schedule `{ date, time }`, only while its own is `expected`. */
    scheduleRelease: (release, { date, time }, expected) => scheduling('schedule_release', {
      release, date: stated(date), time: stated(time), expected_date: stated(expected.date), expected_time: stated(expected.time),
    }),

    /**
     * Publishes a release on `date` with the platforms chosen for it and, with
     * `projectStatus`, gives its project that status; all of it or nothing:
     * `{ release, asset_count, preparable, previous_status, status_asked }`.
     */
    publishRelease: (release, date, projectStatus) => scheduling('publish_release', {
      release, date: stated(date), project_status: stated(projectStatus),
    }),

    /**
     * Gives a release exactly `assets` (`{ asset, role, order }`); with
     * `membership` only which they are, each kept one its role and place. Here
     * and below `{ project_id, added, removed, already, roles, changed }`,
     * how many of each.
     */
    selectReleaseAssets: (release, assets, { membership }) => change('select_release_assets', { release, assets, membership }),

    /** Appends assets, of `project` where it is named; with `once` none may be the release's already. */
    addReleaseAssets: (release, assets, { project, once }) => change('add_release_assets', { release, project, assets, once }),

    /** With `missing` only an asset whose file is missing. */
    removeReleaseAsset: (release, asset, { missing }) => change('remove_release_asset', { release, asset, missing }),

    setReleaseAssetRole: (release, asset, role) => change('set_release_asset_role', { release, asset, role: stated(role) ?? '' }),

    /** One place up, or else down; nothing at the end it is at. */
    moveReleaseAsset: (release, asset, { up }) => change('move_release_asset', { release, asset, up }),

    /**
     * Changes the release signatures: adds or edits one (`name`, `body`),
     * deletes one, gives them another order (`signatures`, their ids) or
     * chooses the default (`signature`, or null for none).
     */
    async changeSignatures(what, { signature, name, body, signatures } = {}) {
      await change('change_signatures', {
        change: what, signature: signature === null ? undefined : stated(signature), name: stated(name), body: stated(body), signatures: signatures && submitted(signatures),
      });
    },

    /** `{ enabled, platforms }`: whether each is another; what is undefined was not submitted. */
    setSocialPreparation: ({ enabled, platforms }) => change('set_social_preparation', { enabled, platforms }),

    /**
     * Saves the preferences of release notifications as submitted, with which
     * channels could send under them (`ready`, their names): the settings as
     * saved. What that stops is cancelled with it.
     */
    saveReleaseNotifications: async (preferences, ready) => (
      await change('save_release_notifications', { preferences, ready })
    ).settings,

    /**
     * Records how a test of a channel ended (`{ outcome, failureCode }`) as its
     * latest result, in the database `generation` it was asked in.
     */
    async recordNotificationTest(generation, channel, { outcome, failureCode = null }) {
      await change('record_notification_test', { generation, channel, outcome, failure_code: failureCode });
    },

    /**
     * The native delivery of a verified keyed creation
     * (`orchestrator.completeNatively`'s `deliver`), as the orchestrator's
     * ledger outcome. `canonical` is the canonical payload the request's own
     * native authority derives the fingerprint from and binds, with its exact
     * original `ticket`, when the specification is authorized. An intent's
     * `delivery` is what this delivery alone supplies and no fingerprint is of.
     */
    async create({ claims, fingerprint, intent: { delivery, ...intent }, canonical }, { ticket }) {
      let summary;
      try {
        summary = await deliver({
          operation: 'create',
          claims: {
            operation_id: claims.operationId,
            generation: claims.generation,
            owner_key: claims.ownerKey,
            operation_type: claims.operationType,
            target_scope: claims.targetScope,
            admission_deadline: claims.admissionDeadline,
            capability: claims.capability,
          },
          fingerprint: { version: fingerprint.version, digest: fingerprint.digest },
          intent,
          ...(delivery === undefined ? {} : { delivery }),
        }, {
          ticket,
          operationType: claims.operationType,
          targetScope: claims.targetScope,
          displayName: canonical.toString('base64'),
          directorySlug: '',
        });
      } catch (err) {
        if (!(err instanceof CatalogueChangeError)) return { disposition: 'not-run' };
        if (err.disposition === 'uncertain') return { disposition: 'outcome-unknown' };
        return { disposition: err.busy ? 'busy' : 'unavailable' };
      }
      const { keyed, fields } = summary;
      if (!keyed || typeof keyed.disposition !== 'string') return { disposition: 'outcome-unknown' };
      return {
        disposition: keyed.disposition,
        replayed: keyed.replayed === true,
        state: keyed.state ?? null,
        outcomeCode: keyed.outcome_code ?? null,
        fields: keyed.replayed === true ? null : fields,
        result: keyed.result,
      };
    },
  });
}
