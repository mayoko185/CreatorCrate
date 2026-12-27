/**
 * The Settings Backup service (L4-WP3-D01): a thin client of the native
 * worker, the only authority over the managed application database Backups
 * (native/creatorcrate-native/src/backup.rs) and their Restore
 * (src/restore.rs). Nothing here opens, copies, validates, lists, deletes,
 * prunes or restores a Backup, and there is no other implementation to fall
 * back to.
 *
 * Creation, deletion and explicit verification are each one phased
 * `database_backup` job, submitted and authorized under the calling web
 * request's own authority and CSRF evidence, delivered without any project
 * coordination (it excludes nothing of any project), and followed to its
 * retained outcome. Listing and inspection only read: they are the worker's
 * `backup_list` and `backup_inspect` reads, authorized from the request's
 * own session evidence as the `GET` pages that show them.
 *
 * No read validates a Backup. Each reports what the worker's session last
 * established (`verification`), and only `verifyBackup` establishes it, for
 * one Backup, because someone asked. A `verified` Backup was valid when its
 * check ended; later corruption of its file is not detected by anything shown
 * here, and a Restore validates its own copy completely whatever is shown.
 *
 * Nothing is listed as a whole inventory (L4-WP3-D04): the Settings table and
 * the overview each take one bounded listing read, whose counts already cover
 * every managed Backup, and a selected Backup is found by its own inspection.
 *
 * Every failure tells what it established: a job the worker never authorized
 * did nothing; once authorized, only its retained outcome tells what it did,
 * and a lost or missing outcome is reported as unconfirmed, never as failed.
 */
import { nativeJobChannel } from './job-delivery.js';
import { isVerifyOutcome } from './worker-protocol.js';
import { isManagedBackupFilename } from '../storage/backup-storage.js';

export const BACKUP_JOB_KIND = 'database_backup';
export const BACKUP_JOB_GRANT = 'database-backup';
// Backups one Settings table page lists (L4-WP3-D04): the default retention
// (10) fits one page, within the worker's page limit (backup::PAGE_LIMIT).
export const BACKUP_TABLE_PAGE_SIZE = 20;
const POLL_MS = 20;

/**
 * A Backup operation that did not establish its success.
 * `disposition`: `not_performed` (nothing was created, deleted or verified),
 * `refused` or `not_found` (a deletion that removed nothing, or a
 * verification of nothing that is a Backup), `busy` (a verification refused
 * for one already running), `unavailable` (a verification that could not tell
 * whether the Backup is valid) or `uncertain` (what it did is unknown). Its message is internal; Settings shows only its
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
   * Validates the managed Backup `filename` completely, now. Resolves once
   * the worker established whether it is valid: `{ filename, status, completedAt,
   * errors }`, `status` being `verified`, or `failed` for the reasons in
   * `errors`. The worker runs one such verification at a time and refuses
   * another at once.
   */
  async function verifyBackup(filename) {
    if (typeof filename !== 'string' || filename === '') {
      throw new NativeBackupError('refused', 'A Backup verification names its file.');
    }
    const summary = await deliver({ operation: 'verify', filename });
    if (!isVerifyOutcome(summary, filename)) {
      throw new NativeBackupError('uncertain', 'The native Backup verification reported no usable outcome.', { outcome: summary });
    }
    switch (summary.outcome) {
      case 'verified':
      case 'failed':
        return { filename: summary.filename, status: summary.outcome, completedAt: summary.completed_at, errors: [...summary.errors] };
      case 'not_found': throw new NativeBackupError('not_found', 'The Backup was not found.', { outcome: summary });
      case 'unavailable': throw new NativeBackupError('unavailable', 'Whether the Backup is valid could not be established.', { outcome: summary });
      case 'refused': throw new NativeBackupError(
        ['busy', 'already_verifying'].includes(summary.refusal) ? 'busy' : 'refused',
        'The Backup verification was refused.', { outcome: summary },
      );
      default: throw new NativeBackupError('not_performed', `The Backup was not verified (${summary.outcome}).`, { outcome: summary });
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

  function verificationOf(verification) {
    return { status: verification.status, completedAt: verification.completed_at };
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

  /**
   * One page of the Settings Backup table (L4-WP3-D04): at most
   * `BACKUP_TABLE_PAGE_SIZE` managed Backups, newest first, the newest older
   * than `after`, the oldest newer than `before`, or the newest of all.
   * Resolves with `{ backups: [{ filename, createdAt, sizeBytes, verification:
   * { status, completedAt } }], total, newer, older, next, previous,
   * verificationCounts }`: `total` every managed Backup, `verificationCounts`
   * how many of them have each status, `newer` and `older` those on either
   * side of the page, `next` and `previous` the cursors (`{ filename,
   * modifiedMs }`) of the older and newer pages, or null. A listing that could
   * not be served rejects.
   */
  async function listBackupPage({ after = null, before = null } = {}) {
    const page = await listPage(BACKUP_TABLE_PAGE_SIZE, { after, before });
    return {
      backups: page.entries.map((entry) => ({ ...metadataOf(entry), verification: verificationOf(entry.verification) })),
      total: page.total,
      newer: page.newer,
      older: page.older,
      next: cursorOf(page.next),
      previous: cursorOf(page.previous),
      verificationCounts: { ...page.verification_counts },
    };
  }

  /**
   * The Settings overview over every managed Backup (L4-WP3-D04): `{ count,
   * verificationCounts, latest }`, `latest` the newest Backup's `{ filename,
   * createdAt, sizeBytes }` or null. One listing read counts the whole
   * inventory in its one pass, so the counts describe the same Backups; one
   * that could not be served rejects, so partial counts are never reported.
   */
  async function summarizeBackups() {
    const page = await listPage(1);
    return {
      count: page.total,
      verificationCounts: { ...page.verification_counts },
      latest: page.entries.length > 0 ? metadataOf(page.entries[0]) : null,
    };
  }

  /**
   * The managed Backup `filename` with what is known of its validity
   * (`verification`: `{ status, completedAt, errors }`), or null when it is not
   * a Backup the listing presents: found by its own inspection, never by
   * listing the others (L4-WP3-D04). A name outside the managed shape is no
   * managed Backup, so it is not found, without asking the worker, which
   * refuses such a name.
   */
  async function findBackup(filename) {
    if (typeof filename !== 'string' || !isManagedBackupFilename(filename)) return null;
    const { entry, verification } = await channelOf().read('backup_inspect', { filename }, { pollMs, consume: (result) => result });
    if (entry === null) return null;
    return { ...metadataOf(entry), verification: { ...verificationOf(verification), errors: [...verification.errors] } };
  }

  return Object.freeze({
    createBackup,
    deleteBackup,
    verifyBackup,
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
