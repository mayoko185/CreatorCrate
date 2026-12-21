/**
 * The Settings Backup service of the connected composition (DBF-L4-WP3,
 * L4-WP3-D01): a thin client of the native worker, which permanently owns the
 * managed application database Backups (native/creatorcrate-native/src/backup.rs)
 * and their Restore (src/restore.rs). Nothing here opens, copies,
 * validates, lists, deletes, prunes or restores a Backup, and nothing falls
 * back to the outgoing Node.js implementation (src/services/backup-service.js),
 * which serves only the non-hosted composition.
 *
 * Creation and deletion change the managed directory: each is one phased
 * `database_backup` job, submitted and authorized under the calling web
 * request's own authority and CSRF evidence, delivered without any project
 * coordination (it excludes nothing of any project), and followed to its
 * retained outcome. Listing and validation only read: they are the worker's
 * `backup_list` and `backup_validate` reads, authorized from the request's
 * own session evidence as the `GET` pages that show them. Nothing is listed
 * or validated as a whole inventory (L4-WP3-D04): the Settings table reads one
 * bounded keyset page and validates only its Backups, a selected Backup is
 * found by its own validity read, and the overview's counts are aggregated
 * page by page holding only the current page and the counts. Each Backup is
 * validated by its own read, so no read holds a read thread for more than
 * one Backup.
 *
 * Every failure tells what it established: a job the worker never authorized
 * did nothing; once authorized, only its retained outcome tells what it did,
 * and a lost or missing outcome is reported as unconfirmed, never as failed.
 */
import { nativeJobChannel } from './job-delivery.js';
import { isManagedBackupFilename } from '../storage/backup-storage.js';

export const BACKUP_JOB_KIND = 'database_backup';
export const BACKUP_JOB_GRANT = 'database-backup';
// The worker's page limit (backup::PAGE_LIMIT).
const PAGE_LIMIT = 100;
// Backups one Settings table page lists and validates (L4-WP3-D04): the
// default retention (10) fits one page, and one table request validates at
// most this many Backups, one read at a time, within the worker's page
// limit and the Backup read share.
export const BACKUP_TABLE_PAGE_SIZE = 20;
const POLL_MS = 20;

/**
 * A Backup operation that did not establish its success.
 * `disposition`: `not_performed` (nothing was created or deleted),
 * `refused` or `not_found` (a deletion that removed nothing) or `uncertain`
 * (what it did is unknown). Its message is internal; Settings shows only its
 * own curated notices.
 */
export class NativeBackupError extends Error {
  constructor(disposition, message, { cause, outcome = null } = {}) {
    super(message, cause === undefined ? undefined : { cause });
    this.name = 'NativeBackupError';
    this.disposition = disposition;
    this.outcome = outcome;
  }
}

/**
 * @param {object} opts
 * @param {object} [opts.connection] - the hosted worker connection
 * @param {() => object} [opts.channel] - its job channel (for tests)
 * @param {number} [opts.pollMs]
 */
export function createNativeBackupService({ connection = null, channel: given = null, pollMs = POLL_MS } = {}) {
  if (!connection && !given) throw new TypeError('createNativeBackupService requires the hosted worker connection.');
  const channelOf = () => (given ? given() : nativeJobChannel(connection));

  // Delivers one Backup job with `specification`; resolves with its retained
  // summary, or rejects with what it established.
  async function deliver(specification) {
    const channel = channelOf();
    const held = channel.reserve(null);
    const delivery = {
      cancelRequested: false, authorizing: null, authorized: false, refusal: undefined, release: true,
    };
    try {
      let jobId;
      try {
        jobId = await channel.admit(null, { kind: BACKUP_JOB_KIND, project: BACKUP_JOB_GRANT });
      } catch (err) {
        throw new NativeBackupError('not_performed', 'The native Backup job was not admitted.', { cause: err });
      }
      let summary;
      try {
        summary = await channel.follow(delivery, {
          projectId: null,
          jobId,
          projectOperationCoordinator: null,
          consume: (reply) => reply.result?.[BACKUP_JOB_KIND] ?? null,
          prepare: async () => ({ text: JSON.stringify(specification), paths: 0 }),
          registration: null,
          pollMs,
        });
      } catch (err) {
        if (!delivery.authorized) {
          throw new NativeBackupError('not_performed', 'The native Backup job did not run.', { cause: err });
        }
        throw new NativeBackupError('uncertain', 'The outcome of the native Backup job is unknown.', { cause: err });
      }
      if (delivery.refusal !== undefined || !delivery.authorized) {
        throw new NativeBackupError('not_performed', 'The native Backup job did not run.', { cause: delivery.refusal });
      }
      if (summary === null || summary.operation !== specification.operation) {
        throw new NativeBackupError('uncertain', 'The native Backup job retained no outcome.');
      }
      return summary;
    } finally {
      held.release();
    }
  }

  /**
   * Creates and publishes one Backup, then applies retention. Resolves once
   * it is published: `{ filename, sizeBytes, createdAt, warnings,
   * pruneWarnings, retention }`, `warnings` naming post-publication cleanup
   * that did not complete and `pruneWarnings` retention that did not (a
   * published Backup is never reported as failed because of either).
   */
  async function createBackup() {
    const summary = await deliver({ operation: 'create' });
    if (summary.outcome === 'published') {
      const retention = summary.retention ?? null;
      const pruneWarnings = [];
      if (retention?.failed > 0) pruneWarnings.push(`${retention.failed} older backup(s) could not be pruned.`);
      if (retention?.unlisted) pruneWarnings.push('Older backups could not be listed for pruning.');
      if (retention?.interrupted) pruneWarnings.push('Pruning was interrupted before it finished.');
      return {
        filename: summary.filename,
        sizeBytes: summary.size_bytes,
        createdAt: summary.created_at,
        warnings: Array.isArray(summary.warnings) ? [...summary.warnings] : [],
        pruneWarnings,
        retention,
      };
    }
    if (summary.outcome === 'uncertain') {
      throw new NativeBackupError('uncertain', 'Whether the Backup was published is unknown.', { outcome: summary });
    }
    // Failed or stopped before publication: nothing was published.
    throw new NativeBackupError('not_performed', `The Backup was not created (${summary.outcome}).`, { outcome: summary });
  }

  /** Deletes the selected managed Backup `filename`. */
  async function deleteBackup(filename) {
    if (typeof filename !== 'string' || filename === '') {
      throw new NativeBackupError('refused', 'A Backup deletion names its file.');
    }
    const summary = await deliver({ operation: 'delete', filename });
    switch (summary.outcome) {
      case 'deleted': return { filename: summary.filename };
      case 'not_found': throw new NativeBackupError('not_found', 'The Backup was not found.', { outcome: summary });
      case 'refused': throw new NativeBackupError('refused', 'The Backup deletion was refused.', { outcome: summary });
      case 'uncertain': throw new NativeBackupError('uncertain', 'Whether the Backup was deleted is unknown.', { outcome: summary });
      default: throw new NativeBackupError('not_performed', `The Backup was not deleted (${summary.outcome}).`, { outcome: summary });
    }
  }

  /**
   * The worker's Restore operations, each one phased Backup job
   * under the calling request's own authority, resolving with its retained
   * outcome summary (`outcome`, `refusal`, `token`, `generation`, ...) as
   * the worker reports it; a job that did not run rejects `not_performed`,
   * one whose outcome is unknown `uncertain`. Preparation is private to the
   * worker and names the zone the application fingerprints notification
   * schedules under (`timeZone`); installation replaces the application
   * database only once the caller has closed its own connection; settlement
   * names the generation the caller adopted, ends the worker's exclusion of
   * new work and removes the Restore's retained material. A discard removes
   * one named reversible preparation only: `{ token }`, held by the request
   * that prepared it, or `{ reference }`, the recovery reference an
   * observation reported for a preparation whose token or reply was lost. An
   * observation (`held`, and `reference` for a reversible preparation) never
   * reports a token, and a reference never authorizes an installation.
   */
  function prepareRestore(filename, { timeZone = null } = {}) {
    return deliver({ operation: 'restore_prepare', filename, ...(timeZone ? { time_zone: timeZone } : {}) });
  }

  function installRestore(token) {
    return deliver({ operation: 'restore_install', token });
  }

  function settleRestore(token, generation) {
    return deliver({ operation: 'restore_settle', token, generation });
  }

  function observeRestore() {
    return deliver({ operation: 'restore_observe' });
  }

  function discardRestore({ token = null, reference = null } = {}) {
    if ((typeof token === 'string') === (typeof reference === 'string')) {
      return Promise.reject(new NativeBackupError('refused', 'A Restore discard names one preparation by its token or its observed reference.'));
    }
    return deliver(typeof token === 'string'
      ? { operation: 'restore_discard', token }
      : { operation: 'restore_discard', reference });
  }

  function metadataOf(entry) {
    return { filename: entry.filename, createdAt: entry.created_at, sizeBytes: entry.size_bytes };
  }

  // A listing cursor as the worker answers it, as Settings carries it.
  function cursorOf(key) {
    return key === null ? null : { filename: key.name, modifiedMs: key.modified_ms };
  }

  // A Settings cursor as the worker takes it, or null.
  function keyOf(cursor) {
    return cursor ? { name: cursor.filename, modified_ms: cursor.modifiedMs } : null;
  }

  async function listPage(limit, { after = null, before = null } = {}) {
    return channelOf().read('backup_list', { limit, after: keyOf(after), before: keyOf(before) }, { pollMs, consume: (result) => result });
  }

  async function validityOf(filename) {
    return channelOf().read('backup_validate', { filename }, { pollMs, consume: (result) => result });
  }

  /**
   * One page of the Settings Backup table (L4-WP3-D04): at most
   * `BACKUP_TABLE_PAGE_SIZE` managed Backups, newest first, the newest older
   * than `after`, the oldest newer than `before`, or the newest of all, each
   * validated by its own read. Resolves with `{ backups: [{ filename,
   * createdAt, sizeBytes, valid }], total, newer, older, next, previous }`:
   * `total` every managed Backup, `newer` and `older` those on either side of
   * the page, `next` and `previous` the cursors (`{ filename, modifiedMs }`)
   * of the older and newer pages, or null. The cursors come from the
   * worker's page, so a Backup that vanished before its validation (dropped
   * from `backups`) never shifts the next page. Nothing beyond the page is
   * held; a listing or validation that could not be served rejects.
   */
  async function listBackupPage({ after = null, before = null } = {}) {
    const page = await listPage(BACKUP_TABLE_PAGE_SIZE, { after, before });
    const backups = [];
    for (const entry of page.entries) {
      const validity = await validityOf(entry.filename);
      if (validity.state === 'absent') continue;
      backups.push({ ...metadataOf(entry), valid: validity.state === 'valid' });
    }
    return {
      backups,
      total: page.total,
      newer: page.newer,
      older: page.older,
      next: cursorOf(page.next),
      previous: cursorOf(page.previous),
    };
  }

  /**
   * The Settings overview's counts over every managed Backup (L4-WP3-D04):
   * `{ count, invalidCount, latest }`, `latest` the newest Backup's
   * `{ filename, createdAt, sizeBytes }` or null. The inventory is read page
   * by page and each Backup validated by its own read, one at a time; only
   * the current page and the counts are held, never the inventory. A Backup
   * that vanished before its validation is not counted; one created after
   * the first page is not seen (no inventory snapshot is claimed). A page or
   * validation that could not be served rejects, so partial counts are never
   * reported as complete.
   */
  async function summarizeBackups() {
    let count = 0;
    let invalidCount = 0;
    let latest = null;
    let after = null;
    for (;;) {
      const page = await listPage(PAGE_LIMIT, { after });
      for (const entry of page.entries) {
        const validity = await validityOf(entry.filename);
        if (validity.state === 'absent') continue;
        count += 1;
        if (validity.state !== 'valid') invalidCount += 1;
        if (latest === null) latest = metadataOf(entry);
      }
      if (page.next === null) return { count, invalidCount, latest };
      after = cursorOf(page.next);
    }
  }

  /**
   * The managed Backup `filename` with its validity, or null when it is not
   * a Backup the listing presents: found by its own validity read, never by
   * listing the others (L4-WP3-D04). A name outside the managed shape is no
   * managed Backup, so it is not found, without asking the worker, which
   * refuses such a name.
   */
  async function findBackup(filename) {
    if (typeof filename !== 'string' || !isManagedBackupFilename(filename)) return null;
    const validity = await validityOf(filename);
    if (validity.state === 'absent' || validity.entry === null) return null;
    return { ...metadataOf(validity.entry), valid: validity.state === 'valid' };
  }

  return Object.freeze({
    native: true,
    createBackup,
    deleteBackup,
    prepareRestore,
    installRestore,
    settleRestore,
    observeRestore,
    discardRestore,
    listBackupPage,
    summarizeBackups,
    findBackup,
  });
}
