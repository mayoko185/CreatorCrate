import { openAppDialogById } from './app-dialogs.js';
import { requestAppConfirmation } from './confirm-dialog.js';
import { isEnhancementBound, markEnhancementBound } from './dom.js';
import { refreshProjectAssetsLiveRegion } from './live-regions.js';

/**
 * Project Assets Recovery Details: a presentation of native recovery, which
 * decides everything. An entry offers exactly the actions its projection
 * lists, and every result is the worker's own.
 *
 * - GET  /projects/:id/assets/processing/recovery reads records only. It runs
 *   once after page initialization (to decide whether an entry point is
 *   shown), on every dialog open, after every action, and when the Processing
 *   dialogs report that recovery state may have changed. Nothing polls.
 * - Check again is the only control that inspects storage, and its reports
 *   enrich the listing that follows it.
 * - Every request but that first read names the database its listing came
 *   from. A listing of a database that was replaced since changes nothing.
 *
 * The same listing counts the earlier records recovery could not take over
 * (`unadoptedLegacy`). They are reported and offer no action.
 *
 * Archived projects render the dialog with `data-recovery-details-read-only`,
 * which only words the summary.
 */

export const RECOVERY_DETAILS_DIALOG_ID = 'processing-recovery-details-dialog';
// Dispatched on the document by the Processing dialogs when recovery state may
// have changed (gate reported, Apply finished or failed). It only triggers GET.
export const RECOVERY_DETAILS_SYNC_EVENT = 'creatorcrate:processing-recovery-sync';

const recoveryUrl = (projectId, action = '') => `/projects/${encodeURIComponent(projectId)}/assets/processing/recovery${action ? `/${action}` : ''}`;

// ─── Presentation (pure: no DOM) ─────────────────────────────────────────

const OPERATION_LABELS = Object.freeze({
  'workflow-prompt': 'Workflow Prompt',
  watermark: 'Watermark',
  archive: 'Archive',
  convert: 'Conversion',
});

const nonEmpty = (value) => typeof value === 'string' && value.length > 0;

export function formatRecoveryTimestamp(value) {
  if (!nonEmpty(value)) return '';
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return '';
  try {
    return new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeStyle: 'short' }).format(date);
  } catch {
    return date.toISOString();
  }
}

// ─── DOM ─────────────────────────────────────────────────────────────────

function setVisible(node, visible) {
  if (!node) return;
  node.hidden = !visible;
  if (visible) node.removeAttribute?.('hidden');
  else node.setAttribute?.('hidden', '');
}

function setButtonBusy(button, busy, { busyLabel, idleLabel } = {}) {
  if (!button) return;
  button.disabled = busy;
  button.setAttribute?.('aria-disabled', String(busy));
  if (busy) button.setAttribute?.('aria-busy', 'true');
  else button.removeAttribute?.('aria-busy');
  if (busyLabel && idleLabel) button.textContent = busy ? busyLabel : idleLabel;
}

function setDisabled(button, disabled) {
  if (!button) return;
  button.disabled = disabled;
  button.setAttribute?.('aria-disabled', String(disabled));
}

function el(document, tag, { className, text, attributes } = {}) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  for (const [name, value] of Object.entries(attributes || {})) node.setAttribute(name, value);
  return node;
}

/**
 * Shows exactly one entry point variant, or none, on the page and in every
 * Processing dialog footer.
 */
function showRecoveryEntryPoint(document, entryPoint) {
  document.querySelectorAll?.('[data-recovery-details-entry]').forEach((container) => {
    container.setAttribute('data-recovery-state', entryPoint);
    setVisible(container, entryPoint !== 'none');
    container.querySelectorAll?.('[data-recovery-entry-variant]').forEach((variant) => {
      setVisible(variant, variant.getAttribute('data-recovery-entry-variant') === entryPoint);
    });
  });
  return entryPoint;
}

async function readJson(response) {
  try { return await response.json(); } catch { return null; }
}

class RecoveryRequestError extends Error {
  constructor(status, code) {
    super('Recovery request failed.');
    this.status = status;
    this.code = code;
  }
}

async function sendRecoveryRequest(fetch, csrf, url, { method = 'GET', body } = {}) {
  let response;
  try {
    response = await fetch(url, {
      method,
      credentials: 'same-origin',
      headers: {
        Accept: 'application/json',
        ...(method === 'GET' ? {} : { 'Content-Type': 'application/json', 'X-CSRF-Token': csrf }),
      },
      ...(body === undefined ? {} : { body: JSON.stringify(body) }),
    });
  } catch {
    throw new RecoveryRequestError(0, 'NETWORK');
  }
  const payload = await readJson(response);
  if (!response.ok || payload?.ok !== true) throw new RecoveryRequestError(response.status, payload?.error?.code);
  return payload;
}

// ─── Recovery presentation ───────────────────────────────────────────────

const ATTENTION_STANDINGS = new Set(['active', 'unavailable', 'conflict']);

export const NATIVE_RECOVERY_MESSAGES = Object.freeze({
  loading: 'Loading Recovery Details…',
  loadFailed: 'Recovery details could not be loaded.',
  busy: 'Another operation is running on this project. Try again when it finishes.',
  reconciling: 'A rescan of this project is already running. Try again when it finishes.',
  storageUnverified: 'CreatorCrate could not confirm this project\'s folder; it may be unavailable or moved. Nothing was checked or changed. Records-only actions such as Acknowledge remain available.',
  stale: 'The affected items changed since you reviewed them, so nothing was changed. The updated list is shown below; review it and confirm again.',
  interrupted: 'Recovery stopped before it reported a result, so what it did is unknown. Nothing is reported as finished or undone; the list shows the records as they are now.',
  scanFailed: 'The rescan failed, so nothing was settled.',
  unavailable: 'Recovery is unavailable right now, so the request could not be completed.',
  recoveryBusy: 'Recovery is busy right now. Try again shortly.',
  databaseChanged: 'The database was replaced since these records were read, so nothing was changed. The list shows the current records.',
  decisionUnavailable: 'This decision is not available for the record as it is now. The list shows its current state.',
  notFound: 'This project no longer exists.',
  network: 'The request could not reach CreatorCrate. Nothing is known to have changed.',
  failed: 'The recovery action could not be completed.',
});

const NATIVE_ERROR_MESSAGES = Object.freeze({
  PROJECT_OPERATION_IN_PROGRESS: NATIVE_RECOVERY_MESSAGES.busy,
  RECONCILIATION_IN_PROGRESS: NATIVE_RECOVERY_MESSAGES.reconciling,
  RECOVERY_STORAGE_UNVERIFIED: NATIVE_RECOVERY_MESSAGES.storageUnverified,
  RECOVERY_CONFIRMATION_STALE: NATIVE_RECOVERY_MESSAGES.stale,
  RECOVERY_INTERRUPTED: NATIVE_RECOVERY_MESSAGES.interrupted,
  RECOVERY_SCAN_FAILED: NATIVE_RECOVERY_MESSAGES.scanFailed,
  RECOVERY_UNAVAILABLE: NATIVE_RECOVERY_MESSAGES.unavailable,
  RECOVERY_BUSY: NATIVE_RECOVERY_MESSAGES.recoveryBusy,
  RECOVERY_DATABASE_CHANGED: NATIVE_RECOVERY_MESSAGES.databaseChanged,
  RECOVERY_DECISION_UNAVAILABLE: NATIVE_RECOVERY_MESSAGES.decisionUnavailable,
  PROJECT_NOT_FOUND: NATIVE_RECOVERY_MESSAGES.notFound,
  NETWORK: NATIVE_RECOVERY_MESSAGES.network,
});

// The errors whose message says the list is current, as they read while the
// records have not been read again: only a new listing makes that true.
const NATIVE_UNREAD_LIST_MESSAGES = Object.freeze({
  RECOVERY_INTERRUPTED: 'Recovery stopped before it reported a result, so what it did is unknown. Nothing is reported as finished or undone. The list still shows the earlier records.',
  RECOVERY_DATABASE_CHANGED: 'The database was replaced since these records were read, so nothing was changed. The list still shows the earlier records.',
  RECOVERY_DECISION_UNAVAILABLE: 'This decision is not available for the record as it is now. The list still shows the earlier records.',
});

/**
 * Human text for a failed native Recovery Details request. Unknown codes are
 * never echoed. `listRead` says whether the records were read again after it.
 */
export function nativeRecoveryErrorMessage(err, fallback = NATIVE_RECOVERY_MESSAGES.failed, { listRead = true } = {}) {
  if (!listRead && Object.hasOwn(NATIVE_UNREAD_LIST_MESSAGES, err?.code)) return NATIVE_UNREAD_LIST_MESSAGES[err.code];
  return Object.hasOwn(NATIVE_ERROR_MESSAGES, err?.code) ? NATIVE_ERROR_MESSAGES[err.code] : fallback;
}

export function nativeRecoveryOperationLabel(label) {
  if (label === 'legacy-gate') return 'Processing restriction';
  if (typeof label === 'string' && label.startsWith('legacy-')) {
    const operation = label.slice('legacy-'.length);
    return Object.hasOwn(OPERATION_LABELS, operation) ? OPERATION_LABELS[operation] : 'Earlier processing';
  }
  return nonEmpty(label) ? label : 'Processing';
}

const plural = (count, one, many = `${one}s`) => `${count} ${count === 1 ? one : many}`;
// "all 3 affected items", or "the affected item".
const every = (count, one) => (count === 1 ? `the ${one}` : `all ${plural(count, one)}`);

// Settled outcomes as the history presents them: badge, tone and explanation.
const RESOLVED_TEXT = ['Resolved', 'success', 'Recovery finished. Nothing here needs your attention.'];
const RESIDUE_TEXT = ['Resolved, leftovers kept', 'neutral',
  'Recovery finished. Some leftover temporary files could not be removed safely and were left in place; recovery no longer needs them.'];
const NATIVE_OUTCOMES = Object.freeze({
  resolved: RESOLVED_TEXT,
  legacy_resolved: RESOLVED_TEXT,
  resolved_with_residue: RESIDUE_TEXT,
  legacy_resolved_with_residue: RESIDUE_TEXT,
  legacy_obsolete: ['No longer relevant', 'neutral', 'This record from an earlier version no longer referred to anything that needed recovery.'],
  legacy_accepted: ['Current files accepted', 'success', 'The project\'s current files were accepted after a complete rescan.'],
  accepted_unresolved: ['Accepted as it stood', 'neutral',
    'The situation was accepted as it stood. Missing or uncertain data was not restored, and no files were deleted.'],
  kept: ['Left in place', 'neutral', 'The files were left as they were and CreatorCrate stopped tracking this recovery.'],
});

const conditionParts = (condition) => (Array.isArray(condition) ? condition : [condition]);

function operationConditionText(condition) {
  const [kind] = conditionParts(condition);
  switch (kind) {
    case 'unadopted_directory': return 'A folder this processing prepared still holds data; it was left in place.';
    case 'registration_due': return 'Recording the results in the catalogue has not finished yet.';
    case 'registration_refused': return 'Recording the results in the catalogue was refused.';
    // A database failure, never a refusal: the files stay protected and the
    // recording is attempted again; whether it already succeeded is decided
    // from the database's own record, never assumed.
    case 'registration_unresolved': return conditionParts(condition)[3] === true
      ? 'Recording the results in the catalogue could not be completed because the database was temporarily unavailable. It will be tried again automatically; the files are kept and protected meanwhile.'
      : 'Recording the results in the catalogue could not be completed because of a database problem. Nothing was refused and the files are kept and protected; Check again retries it once the problem is resolved.';
    case 'database_failure': return 'Part of this recovery could not be recorded because of a database problem. Nothing was changed for it, and the next check tries again.';
    case 'private_data_missing': return 'A recovery copy that may hold the only copy of some data is missing. That data has not been restored.';
    case 'residue': return 'A leftover temporary file was left in place; recovery does not need it.';
    case 'refused': return 'CreatorCrate could not act on part of this recovery, so nothing there was changed.';
    case 'acceptance_required': return 'Processing stays restricted until the project\'s current files are accepted.';
    case 'archived': return 'The project is archived, so its files were only checked, not changed.';
    case 'compensation_due': return 'A folder created by a refused change is due to be removed; Check again removes it only while it is empty.';
    default: return null;
  }
}

function itemConditionText(condition) {
  const [kind] = conditionParts(condition);
  switch (kind) {
    case 'uncertain': return 'Whether this change finished could not be established.';
    case 'retained': return 'Its original is kept for recovery.';
    // The refusal does not establish why, such as an occupied destination;
    // its diagnostic is under technical details.
    case 'restoration_refused': return 'Its original could not be restored.';
    case 'kept_stage': return 'Its recovery copy is kept.';
    case 'candidate_due': return 'Its prepared output was not published.';
    case 'unauthorized': return 'CreatorCrate cannot confirm this copy is its own, so it does not act on it.';
    // A refused category creation's own directory, removed only while
    // empty; due is not done, whatever the operation's overall standing.
    case 'compensation_due': return 'Its folder was created by a change that was refused; Check again removes it only if it is still empty.';
    default: return null;
  }
}

const ITEM_ROLES = Object.freeze({
  original: 'Original backup',
  candidate: 'Prepared output',
  public_tracking: 'Project file',
  unrecognized: 'Unrecognized record',
});
const ITEM_STATES = Object.freeze({
  planned: 'Not started',
  applied: 'Change applied',
  not_applied: 'Not applied',
  uncertain: 'Outcome unknown',
});

// Adopted tracking of a published file, and an unrecognized record, are
// recorded `uncertain` only so their paths stay protected until a rescan:
// their state is not an unknown outcome of a change CreatorCrate made.
const TRACKING_ROLES = new Set(['public_tracking', 'unrecognized']);

function itemStateText(item) {
  if (item?.role === 'unrecognized') return 'not acted on';
  if (TRACKING_ROLES.has(item?.role)) return item?.awaiting_scan || item?.pending ? 'awaiting a rescan' : 'tracked';
  return Object.hasOwn(ITEM_STATES, item?.state) ? ITEM_STATES[item.state] : 'Unknown';
}

// The narrowest disposal each recorded retained kind admits: a directory
// only while empty, never recursively.
const DISPOSAL_MODES = Object.freeze({ file: 'file', directory: 'empty_directory' });

export function presentNativeRecoveryItem(item) {
  const notes = (Array.isArray(item?.conditions) ? item.conditions : []).map(itemConditionText).filter(Boolean);
  if (item?.critical) notes.push('It may hold the only copy of its data.');
  if (item?.awaiting_scan) notes.push('Its path waits for a rescan.');
  else if (item?.pending) notes.push('Its path is protected: other operations leave it alone until recovery settles it.');
  if (item?.restorable) notes.push('CreatorCrate tries to put the original back by itself; Check again tries immediately.');
  return {
    ordinal: item?.ordinal,
    path: nonEmpty(item?.path) ? item.path : '',
    role: Object.hasOwn(ITEM_ROLES, item?.role) ? ITEM_ROLES[item.role] : 'Project file',
    state: itemStateText(item),
    copy: item?.staged && nonEmpty(item.stage) ? item.stage : null,
    notes,
    disposable: item?.disposable === true,
    retainedKind: Object.hasOwn(DISPOSAL_MODES, item?.retained_kind) ? item.retained_kind : null,
  };
}

const NATIVE_ACTION_LABELS = Object.freeze({
  rescan: 'Rescan affected files',
  accept_current_files: 'Accept current files',
  accept_current_situation: 'Accept current situation',
  keep: 'Leave files and stop tracking',
  acknowledge: 'Acknowledge',
});

function attentionStatus(entry, actions, conditions, items, resumed) {
  // Live work, or a decision about it already under way, is not interrupted.
  if (conditions.some((c) => conditionParts(c)[0] === 'in_progress')) {
    return ['In progress', 'neutral', 'This processing or recovery is still running. CreatorCrate leaves it alone until it finishes.'];
  }
  if (entry.standing === 'unavailable') {
    return ['Storage unavailable', 'warning', `The last check could not reach the storage holding these files, so nothing about them was concluded. ${resumed
      ? 'CreatorCrate automatically tries again when the storage returns; Check again tries immediately.'
      : 'Check again once the storage is available.'}`];
  }
  if (entry.standing === 'conflict') {
    return ['Restoration refused', 'danger', 'Original file could not be restored.'];
  }
  if (actions.has('accept_current_files') || conditions.some((c) => conditionParts(c)[0] === 'acceptance_required')) {
    return ['Processing restricted', 'warning', 'Earlier processing may have changed files here without recording which ones. Processing stays restricted until you accept the project\'s current files.'];
  }
  if (items.some((item) => item?.state === 'uncertain' && !TRACKING_ROLES.has(item.role)) || conditions.some((c) => conditionParts(c)[0] === 'private_data_missing')) {
    return ['Outcome uncertain', 'warning', 'CreatorCrate cannot tell whether some changes finished. The affected paths stay protected and nothing is assumed restored.'];
  }
  return ['Needs attention', 'warning', `Recovery of this processing has not finished. ${resumed
    ? 'CreatorCrate automatically retries what it can safely continue, such as when storage returns; Check again tries immediately. Decisions are left to you.'
    : 'Check again lets CreatorCrate finish what it safely can.'}`];
}

const STORAGE_TEXT = Object.freeze({
  answered: 'Checked by the last Check again.',
  unavailable: 'The last Check again could not reach them.',
  not_observed: 'Not checked here: opening Recovery Details reads records only.',
});

/**
 * Operator-facing view of one projection entry. Pure. Recorded paths are
 * project-relative; operation identifiers and protocol terms appear only
 * under technical details. Recovery never resumes by itself in an archived
 * project (`readOnly`) or for a record of a replaced database, so neither is
 * told that it does.
 */
export function presentNativeRecoveryEntry(entry, { readOnly = false } = {}) {
  const history = !ATTENTION_STANDINGS.has(entry?.standing);
  const actions = new Set(Array.isArray(entry?.actions) ? entry.actions : []);
  const conditions = Array.isArray(entry?.conditions) ? entry.conditions : [];
  const rawItems = Array.isArray(entry?.items) ? entry.items : [];
  let statusLabel;
  let statusTone;
  let summary;
  if (history) {
    [statusLabel, statusTone, summary] = Object.hasOwn(NATIVE_OUTCOMES, entry?.outcome)
      ? NATIVE_OUTCOMES[entry.outcome]
      : ['Resolved', 'neutral', 'Recovery of this processing has finished.'];
    if (entry?.standing === 'settled_automatically') statusLabel = 'Resolved automatically';
  } else {
    [statusLabel, statusTone, summary] = attentionStatus(entry || {}, actions, conditions, rawItems, !readOnly && entry?.other_generation !== true);
  }
  const facts = [];
  if (entry?.origin === 'legacy' && !nonEmpty(entry.since)) facts.push({ label: 'Recorded by', value: 'An earlier version of CreatorCrate' });
  if (entry?.other_generation) {
    facts.push({ label: 'Database', value: 'Recorded before this database was restored from a backup. Its changes are never replayed; it can only be accepted as it stands.' });
  }
  if (!history && Object.hasOwn(STORAGE_TEXT, entry?.storage?.state)) facts.push({ label: 'Files', value: STORAGE_TEXT[entry.storage.state] });
  const decisions = [];
  if (history) {
    if (actions.has('acknowledge')) decisions.push('acknowledge');
  } else {
    for (const name of ['rescan', 'accept_current_files', 'accept_current_situation', 'keep']) {
      if (actions.has(name)) decisions.push(name);
    }
  }
  const timestamp = (ms) => (Number.isSafeInteger(ms) ? new Date(ms).toISOString() : null);
  return {
    key: entry?.operation_id ?? '',
    operationId: entry?.operation_id ?? null,
    section: history ? 'history' : 'attention',
    origin: entry?.origin === 'legacy' ? 'legacy' : 'native',
    title: nativeRecoveryOperationLabel(entry?.label),
    statusLabel,
    statusTone,
    summary,
    conditions: conditions.map(operationConditionText).filter(Boolean),
    facts,
    since: nonEmpty(entry?.since) ? entry.since : null,
    recordedAt: timestamp(entry?.created_at),
    settledAt: history ? timestamp(entry?.updated_at) : null,
    items: rawItems.map(presentNativeRecoveryItem),
    complete: entry?.complete !== false,
    actions: decisions.map((name) => ({ name, label: NATIVE_ACTION_LABELS[name] })),
    dispose: !history && actions.has('dispose'),
    technical: [
      ['Operation', entry?.operation_id],
      ['Label', entry?.label],
      ['Origin', entry?.origin],
      ['Phase', entry?.phase],
      ['Outcome', entry?.outcome],
      ['Standing', entry?.standing],
      ['Storage', entry?.storage?.state === 'unavailable' && nonEmpty(entry.storage.error)
        ? `unavailable: ${entry.storage.error}` : entry?.storage?.state],
      // The worker's own diagnostics, shortened by it.
      ...conditions.filter((c) => nonEmpty(conditionParts(c)[1])).map((c) => ['Condition', `${conditionParts(c)[0]}: ${conditionParts(c)[1]}`]),
      ...rawItems.flatMap((item) => (Array.isArray(item?.conditions) ? item.conditions : [])
        .filter((c) => nonEmpty(conditionParts(c)[1]))
        .map((c) => [`Item ${item.ordinal}`, `${conditionParts(c)[0]}: ${conditionParts(c)[1]}`])),
    ].filter(([, value]) => nonEmpty(value)).map(([label, value]) => ({ label, value })),
  };
}

/** Pages of one listing, in order: an entry continued on a later page joins the entry it continues. */
export function mergeNativeRecoveryPage(entries, page) {
  const merged = entries.map((entry) => ({ ...entry, items: [...(entry.items || [])] }));
  for (const entry of Array.isArray(page?.entries) ? page.entries : []) {
    const earlier = entry?.continued
      ? merged.findLast((candidate) => candidate.operation_id === entry.operation_id)
      : null;
    if (earlier) {
      earlier.items.push(...(entry.items || []));
      earlier.complete = entry.complete;
    } else {
      merged.push({ ...entry, items: [...(entry?.items || [])] });
    }
  }
  return merged;
}

const inProgressEntry = (entry) => Array.isArray(entry?.conditions)
  && entry.conditions.some((c) => conditionParts(c)[0] === 'in_progress');

/**
 * What the listing says about the earlier records recovery has not taken
 * over, or null when there are none. They keep their protection and offer no
 * action, so this only reports them.
 */
export function presentUnadoptedLegacy(view) {
  const {
    records = 0, files = 0, restrictsProcessing = false, processingActive = false, handingOver = false,
  } = view?.unadoptedLegacy ?? {};
  if (records === 0) return null;
  const covering = files > 0 ? ` (${plural(files, 'recorded file')})` : '';
  const paragraphs = [
    `${plural(records, 'earlier recovery record')}${covering} ${records === 1 ? 'has' : 'have'} not been taken over by recovery.`,
    'CreatorCrate keeps them exactly as they were recorded. No action is available for them here.',
  ];
  if (processingActive) paragraphs.push('Processing is running in this project now, so some of them may belong to it.');
  if (handingOver) paragraphs.push('Recovery is taking over what the last processing left. Open Recovery Details again to see the result.');
  if (restrictsProcessing) paragraphs.push('Processing of this project stays closed while they remain.');
  return { paragraphs };
}

export function presentNativeRecoverySummary(view, { readOnly = false } = {}) {
  const entries = Array.isArray(view?.entries) ? view.entries : [];
  const unadopted = presentUnadoptedLegacy(view) !== null;
  const active = entries.filter((entry) => ATTENTION_STANDINGS.has(entry?.standing));
  const inProgress = active.filter(inProgressEntry).length;
  const attention = active.length - inProgress;
  const history = entries.length - active.length;
  const restricted = view?.processingRestricted === true;
  const paragraphs = [];
  let tone;
  if (restricted) {
    tone = 'warning';
    paragraphs.push(readOnly
      ? 'Recovery needs a decision before this project can be processed again.'
      : 'Processing is restricted for this project until the current files are accepted below.');
  }
  if (attention > 0) {
    tone ??= 'warning';
    paragraphs.push(`${plural(attention, 'recovery record')} ${attention === 1 ? 'needs' : 'need'} attention.`);
  }
  if (inProgress > 0) {
    tone ??= 'info';
    paragraphs.push(`${plural(inProgress, 'record')} ${inProgress === 1 ? 'is' : 'are'} still in progress; CreatorCrate leaves ${inProgress === 1 ? 'it' : 'them'} alone until ${inProgress === 1 ? 'it finishes' : 'they finish'}.`);
  }
  if (history > 0) {
    tone ??= 'info';
    paragraphs.push(`${plural(history, 'resolved recovery notice')} can be acknowledged. Acknowledging changes no files.`);
  }
  if (unadopted) {
    tone = 'warning';
    paragraphs.push('Earlier recovery records remain that recovery has not taken over. They are described below.');
  } else if (entries.length === 0) {
    tone = 'success';
    paragraphs.push('Nothing needs attention and there is no unacknowledged recovery history.');
  }
  if (view?.next) paragraphs.push('More recovery records are available below.');
  return {
    tone,
    paragraphs,
    entryPoint: (restricted && 'gated') || (unadopted && 'unadopted') || (entries.length > 0 ? 'evidence' : 'none'),
    showCheck: entries.some((entry) => Array.isArray(entry?.actions) && entry.actions.includes('check_again')),
  };
}

const ARCHIVED_REASONS = ['mutations are withheld while the project is archived', 'scans are withheld while the project is archived'];
const STALE_REASON = 'the obligations changed since they were presented';

export function nativeRecoveryRefusalIsStale(job) {
  return job?.refused === true && typeof job.result?.reason === 'string' && job.result.reason.includes(STALE_REASON);
}

/**
 * How a listing read after an action holds the record it was about: `open`,
 * `settled`, `unlisted`, or null when the listing does not reach that far.
 */
export function nativeRecoveryRecordStanding(view, operationId) {
  const entry = (Array.isArray(view?.entries) ? view.entries : []).find((candidate) => candidate.operation_id === operationId);
  if (entry) return ATTENTION_STANDINGS.has(entry.standing) ? 'open' : 'settled';
  return view?.next ? null : 'unlisted';
}

const listNote = (read) => (read ? 'The list shows the current records.' : 'The list still shows the earlier records.');

/**
 * Why a refused action did nothing. The worker's reason is a diagnostic that
 * names internal identifiers, so it is never shown: the records read after
 * the refusal (`read`, null until they are) say what became of the record.
 */
function refusalText(job, action, read) {
  const reason = typeof job?.result?.reason === 'string' ? job.result.reason : '';
  if (ARCHIVED_REASONS.some((text) => reason.includes(text))) {
    return 'This project is archived, so its files cannot be changed or rescanned. Nothing was changed.';
  }
  if (action === 'check') return `Recovery could not carry out this check, so nothing was changed. ${listNote(read)}`;
  // Being resolved is what Acknowledge requires, so it never explains its refusal.
  if (read?.record === 'settled' && action !== 'acknowledge') {
    return `This record has already been resolved, so this action is no longer needed and changed nothing. ${listNote(read)}`;
  }
  if (read?.record === 'unlisted') {
    return `This record has been updated since and is no longer listed, so this action is no longer needed and changed nothing. ${listNote(read)}`;
  }
  if (nativeRecoveryRefusalIsStale(job)) {
    return read ? NATIVE_RECOVERY_MESSAGES.stale
      : `The affected items changed since you reviewed them, so nothing was changed. ${listNote(read)}`;
  }
  if (job.result?.in_progress) {
    return `Other recovery work on this record is still running, so this action changed nothing. Try again when it finishes. ${listNote(read)}`;
  }
  return `This action is not available for the record as it is now, so nothing was changed.${read ? '' : ' The record may already have been updated or resolved.'} ${listNote(read)}`;
}

// A job that did not succeed, as the worker settled it.
function unsettledText(job, what, action, read) {
  if (job?.refused) return refusalText(job, action, read);
  if (job?.state === 'cancelled') return `${what} was stopped before it finished. The list shows what it recorded.`;
  return `${what} did not finish. The list shows what it recorded.`;
}

/**
 * The result of Check again, as its job settled. `read`, here and below, is
 * what the records read after the action say of its record
 * (`{ record: nativeRecoveryRecordStanding(…) }`), or null while they have
 * not been read again.
 */
export function nativeCheckMessage(job, read = null) {
  if (job?.state !== 'succeeded' || job.result?.status !== 'checked') {
    // A check can end early after results were already recorded; that stays true.
    const committed = job?.result?.status === 'checked' ? job.result.registrations?.committed || 0 : 0;
    const recorded = committed > 0
      ? ` Results were recorded in the catalogue ${committed === 1 ? 'once' : `${committed} times`} before it ended, and that stays recorded.`
      : '';
    return `${unsettledText(job, 'Check again', 'check', read)}${recorded}`;
  }
  const {
    operations = 0, settled = 0, in_progress: inProgress = 0, native_pass: nativePass,
  } = job.result;
  const parts = [operations === 0
    ? 'Check complete. Nothing needed recovery.'
    : `Check complete: ${plural(operations, 'recovery record')} checked, ${settled} resolved.`];
  if (inProgress > 0) parts.push(`${plural(inProgress, 'record')} still in progress ${inProgress === 1 ? 'was' : 'were'} left alone.`);
  if (nativePass === 'withheld_archived') parts.push('This project is archived, so its files were only checked, not changed.');
  return parts.join(' ');
}

/** The result of an explicit decision settled by one job. */
export function nativeDecisionMessage(action, job, read = null) {
  if (job?.state !== 'succeeded') return unsettledText(job, NATIVE_ACTION_LABELS[action] || 'The action', action, read);
  if (action === 'acknowledge') return 'Notice acknowledged. No files were changed.';
  if (action === 'keep') return 'Files left as they were. CreatorCrate no longer tracks this recovery.';
  return 'Done.';
}

const COVERAGE_TEXT = Object.freeze({
  held: (n) => `${n} held by another operation`,
  indeterminate: (n) => `${n} could not be determined`,
});

/**
 * The result of a rescan, "Accept current files" or "Accept current
 * situation": the request, the scan and the native settlement, each as it
 * actually ended. Only a settled outcome is presented as resolved.
 */
export function nativeReconciliationMessage(action, outcome, read = null) {
  const what = NATIVE_ACTION_LABELS[action] || 'The rescan';
  const { request, scan, settlement } = outcome || {};
  if (request?.state !== 'succeeded') return unsettledText(request, what, action, read);
  if (!scan) return 'Nothing needed rescanning.';
  if (settlement?.state !== 'succeeded') {
    return settlement?.refused
      ? `The rescan finished, but recovery refused to settle it, so nothing was settled.${read?.record === 'settled' ? ' This record has already been resolved.' : ''} ${listNote(read)}`
      : 'The rescan finished, but settling it did not complete. The list shows what was recorded.';
  }
  const { released = 0, requested = 0, outcome: settled = null } = settlement.result || {};
  if (settled === 'accepted_unresolved') {
    return `Current situation accepted. The rescan covered ${every(requested, 'affected item')}. Missing or uncertain data was not restored, nothing was registered as successful and no files were deleted.`;
  }
  if (settled === 'legacy_accepted') {
    return 'Current files accepted after a complete rescan of the project. This record no longer restricts processing.';
  }
  if (settled !== null) return `Rescan complete: ${every(requested, 'affected item')} reconciled, and this recovery is resolved.`;
  const details = Object.entries(scan.counts || {})
    .filter(([coverage]) => Object.hasOwn(COVERAGE_TEXT, coverage))
    .map(([coverage, count]) => COVERAGE_TEXT[coverage](count));
  const why = details.length > 0 ? ` Of the rescanned paths, ${details.join(' and ')}.` : '';
  if (action === 'accept_current_files') {
    return `The rescan could not reconcile the whole project, so the current files were not accepted and processing stays restricted.${why}`;
  }
  if (action === 'accept_current_situation') {
    return `The rescan reconciled ${released} of ${plural(requested, 'affected item')}, so the situation was not accepted. The rest stay protected; resolve what holds them, then try again.${why}`;
  }
  if (released >= requested) {
    return `The rescan reconciled ${every(requested, 'affected item')}, but this recovery remains open: what is still listed needs a decision.`;
  }
  return `The rescan reconciled ${released} of ${plural(requested, 'affected item')}. The rest stay protected and this recovery remains open.${why}`;
}

/**
 * Whether the records of a listing still hold the recovery copy `item`
 * (a presented item) of `operationId`: `null` when the listing does not
 * reach that far. A settled operation keeps no recovery copy here.
 */
export function nativeRecoveryCopyRemains(view, operationId, item) {
  const entries = Array.isArray(view?.entries) ? view.entries : [];
  const entry = entries.find((candidate) => candidate.operation_id === operationId);
  if (!entry) return view?.next ? null : false;
  if (!ATTENTION_STANDINGS.has(entry.standing)) return false;
  const current = (entry.items || []).find((candidate) => candidate.ordinal === item.ordinal);
  if (!current) return entry.complete === false ? null : false;
  return current.staged === true && (item.copy === null || current.stage === item.copy);
}

/** One relinquished obligation as a decision's review lists it. */
export function nativeObligationText(obligation) {
  const [kind, , subject] = Array.isArray(obligation) ? obligation : [];
  const named = nonEmpty(subject) ? subject : 'an item';
  switch (kind) {
    case 'kept_stage': return `Recovery copy ${named} stays where it is and is no longer tracked.`;
    case 'unauthorized': return `${named}: an unrecognized record. Left as it is and no longer tracked.`;
    case 'uncertain': return `${named}: its outcome is unknown. Accepted as it stands; nothing is restored.`;
    case 'unreconciled': return `${named}: accepted as it is now, once the rescan reconciles it.`;
    default: return `${named}: no longer tracked.`;
  }
}

const NATIVE_BUSY = Object.freeze({
  check: 'Checking the project\'s files…',
  rescan: 'Rescanning the affected files…',
  accept_current_files: 'Rescanning the project…',
  accept_current_situation: 'Accepting the current situation…',
  keep: 'Stopping tracking…',
  dispose: 'Deleting the recovery copy…',
  acknowledge: 'Acknowledging…',
  review: 'Reading what this decision affects…',
});

function createNativeController(document, root, deps) {
  const projectId = root.getAttribute('data-project-id');
  const csrf = root.getAttribute('data-csrf') || '';
  // Server-rendered from the project's archived state; it only words the
  // summary, since native recovery decides which actions an archived
  // project is offered.
  const readOnly = root.hasAttribute('data-recovery-details-read-only');
  const node = (name) => root.querySelector(`[data-recovery-details-${name}]`);
  const request = (url, options) => sendRecoveryRequest(deps.fetch, csrf, url, options);
  const state = {
    view: null,
    loading: false,
    loadFailed: false,
    generation: 0,
    busy: null,
    // { operationId, decision, digest, obligations } while a decision is reviewed.
    review: null,
    // The control an action began from, until its result is shown.
    focus: null,
  };

  function status(message) {
    const target = node('status');
    if (target) target.textContent = message || '';
  }

  function error(message) {
    const target = node('error');
    if (!target) return;
    (target.querySelector('[data-recovery-details-error-text]') || target).textContent = message || '';
    setVisible(target, Boolean(message));
  }

  // A page or a check's reports continue one listing, so they name its database.
  function listUrl(reportsOf, after = null) {
    const query = reportsOf || after ? [`database=${encodeURIComponent(state.view.database)}`] : [];
    if (reportsOf) query.push(`reports=${encodeURIComponent(reportsOf)}`);
    if (after) query.push(`after=${encodeURIComponent(JSON.stringify(after))}`);
    return `${recoveryUrl(projectId)}${query.length > 0 ? `?${query.join('&')}` : ''}`;
  }

  /**
   * The first page of the listing, records only. `reportsOf` is the Check
   * again job just run, whose findings enrich this listing; a result that
   * has meanwhile expired falls back to the plain records.
   */
  async function load({ reportsOf = null } = {}) {
    const generation = ++state.generation;
    state.loading = true;
    render();
    try {
      let payload;
      try {
        payload = await request(listUrl(reportsOf));
      } catch (err) {
        if (!reportsOf || !['RECOVERY_RESULT_EXPIRED', 'RECOVERY_DATABASE_CHANGED'].includes(err?.code)) throw err;
        reportsOf = null;
        payload = await request(listUrl(null));
      }
      if (generation !== state.generation) return;
      state.view = {
        database: payload.database,
        unadoptedLegacy: payload.unadoptedLegacy ?? null,
        processingRestricted: payload.processingRestricted === true,
        entries: mergeNativeRecoveryPage([], payload),
        next: payload.next ?? null,
        reportsOf,
      };
      if (state.loadFailed) error('');
      state.loadFailed = false;
      if (state.review && !state.view.entries.some((entry) => entry.operation_id === state.review.operationId
        && ATTENTION_STANDINGS.has(entry.standing))) {
        state.review = null;
      }
    } catch (err) {
      if (generation !== state.generation) return;
      state.loadFailed = true;
      if (state.view) error(nativeRecoveryErrorMessage(err, NATIVE_RECOVERY_MESSAGES.loadFailed, { listRead: false }));
    } finally {
      if (generation === state.generation) {
        state.loading = false;
        if (state.view) showRecoveryEntryPoint(document, presentNativeRecoverySummary(state.view).entryPoint);
        render();
      }
    }
  }

  async function more() {
    const view = state.view;
    if (!view?.next || state.loading || state.busy) return;
    const generation = ++state.generation;
    state.loading = true;
    state.focus = { control: 'more' };
    render();
    try {
      const payload = await request(listUrl(view.reportsOf, view.next));
      if (generation !== state.generation) return;
      state.view = { ...view, entries: mergeNativeRecoveryPage(view.entries, payload), next: payload.next ?? null };
    } catch (err) {
      if (generation === state.generation) error(nativeRecoveryErrorMessage(err, NATIVE_RECOVERY_MESSAGES.loadFailed, { listRead: false }));
    } finally {
      if (generation === state.generation) {
        state.loading = false;
        render();
        restoreFocus();
      }
    }
  }

  // ── rendering ──

  const controlKey = (operationId, control, ordinal = null) => `${operationId}:${control}${ordinal === null ? '' : `:${ordinal}`}`;
  const controlNamed = (key) => Array.from(root.querySelectorAll('[data-recovery-control]'))
    .find((candidate) => candidate.getAttribute('data-recovery-control') === key) || null;

  function button(label, control, { tone = 'secondary', onClick }) {
    const element = el(document, 'button', {
      className: `button button-small button-${tone}`,
      text: label,
      attributes: { type: 'button', 'data-recovery-control': control },
    });
    setDisabled(element, state.busy !== null || state.loading);
    element.addEventListener('click', (event) => {
      event?.preventDefault?.();
      onClick(element);
    });
    return element;
  }

  function facts(view, entry) {
    const list = el(document, 'dl', { className: 'processing-recovery-entry-facts' });
    const fact = (label, value, timestamp = null) => {
      list.append(el(document, 'dt', { text: label }));
      const dd = el(document, 'dd');
      if (timestamp) dd.append(el(document, 'time', { text: value, attributes: { datetime: timestamp } }));
      else dd.textContent = value;
      list.append(dd);
    };
    // An adopted record keeps the time the earlier version recorded it;
    // its own record dates from the upgrade that took it over.
    const since = formatRecoveryTimestamp(view.since);
    if (since) fact('Recorded by an earlier version', since, view.since);
    const recorded = formatRecoveryTimestamp(view.recordedAt);
    if (recorded) fact(view.origin === 'legacy' ? 'Taken over' : 'Recorded', recorded, view.recordedAt);
    const settled = formatRecoveryTimestamp(view.settledAt);
    if (settled) fact('Resolved', settled, view.settledAt);
    view.facts.forEach(({ label, value }) => fact(label, value));
    if (view.items.length > 0 && view.section === 'attention') {
      fact('Affected items', entry.complete === false ? `${view.items.length} listed so far` : String(view.items.length));
    }
    return list;
  }

  function itemList(view) {
    const list = el(document, 'ul', { className: 'processing-recovery-items' });
    for (const item of view.items) {
      const row = el(document, 'li', {
        className: 'processing-recovery-item',
        attributes: { 'data-recovery-item': String(item.ordinal) },
      });
      const heading = el(document, 'p', { className: 'processing-recovery-item-heading' });
      heading.append(
        el(document, 'code', { className: 'processing-recovery-path', text: item.path }),
        el(document, 'span', { text: ` — ${item.role}, ${item.state.toLowerCase()}` }),
      );
      row.append(heading);
      if (item.copy) {
        const copy = el(document, 'p', { className: 'processing-recovery-item-copy', text: 'Recovery copy: ' });
        copy.append(el(document, 'code', { className: 'processing-recovery-path', text: item.copy }));
        row.append(copy);
      }
      item.notes.forEach((note) => row.append(el(document, 'p', { className: 'processing-recovery-item-note', text: note })));
      // A native disposal names the kind its records give; without it, none is offered.
      if (view.dispose && item.disposable && (view.origin === 'legacy' || item.retainedKind !== null)) {
        row.append(button('Delete recovery copy', controlKey(view.operationId, 'dispose', item.ordinal), {
          onClick: (opener) => { void dispose(view, item, opener); },
        }));
      }
      list.append(row);
    }
    return list;
  }

  function reviewSection(view) {
    const review = state.review;
    const action = review.decision === 'keep' ? 'keep' : 'accept_current_situation';
    const section = el(document, 'section', {
      className: 'processing-recovery-review',
      attributes: { 'data-recovery-review': review.operationId, 'aria-label': `What ${NATIVE_ACTION_LABELS[action]} affects` },
    });
    section.append(el(document, 'p', {
      className: 'processing-recovery-entry-recommendation',
      text: `${NATIVE_ACTION_LABELS[action]} affects ${plural(review.obligations.length, 'item')}:`,
    }));
    const list = el(document, 'ul', { className: 'processing-recovery-items' });
    review.obligations.forEach((obligation) => list.append(el(document, 'li', {
      className: 'processing-recovery-item', text: nativeObligationText(obligation),
    })));
    section.append(list);
    const actions = el(document, 'div', { className: 'processing-recovery-entry-actions' });
    actions.append(
      button(`${NATIVE_ACTION_LABELS[action]}…`, controlKey(view.operationId, 'confirm'), {
        tone: 'primary', onClick: (opener) => { void confirmReviewed(view, opener); },
      }),
      button('Cancel', controlKey(view.operationId, 'cancel-review'), {
        onClick: () => {
          state.review = null;
          state.focus = { key: controlKey(view.operationId, action) };
          render();
          restoreFocus();
        },
      }),
    );
    section.append(actions);
    return section;
  }

  function renderEntry(entry) {
    const view = presentNativeRecoveryEntry(entry, { readOnly });
    const item = el(document, 'li', {
      className: `processing-recovery-entry processing-recovery-entry--${view.section}`,
      attributes: { 'data-recovery-entry': view.key, 'data-recovery-entry-origin': view.origin },
    });
    const header = el(document, 'div', { className: 'processing-recovery-entry-header' });
    const heading = el(document, 'h4', { className: 'processing-recovery-entry-title' });
    heading.append(el(document, 'span', { className: 'processing-recovery-entry-operation', text: view.title }));
    header.append(heading, el(document, 'span', {
      className: `status-badge status-badge--${view.statusTone} processing-recovery-entry-status`,
      text: view.statusLabel,
      attributes: { 'data-recovery-entry-status': '' },
    }));
    item.append(header);
    item.append(el(document, 'p', {
      className: 'processing-recovery-entry-recommendation',
      text: view.summary,
      attributes: { 'data-recovery-entry-summary': '' },
    }));
    view.conditions.forEach((text) => item.append(el(document, 'p', { className: 'processing-recovery-entry-recommendation', text })));
    item.append(facts(view, entry));
    if (view.items.length > 0 && view.section === 'attention') item.append(itemList(view));
    if (view.actions.length > 0) {
      const actions = el(document, 'div', { className: 'processing-recovery-entry-actions' });
      view.actions.forEach(({ name, label }) => actions.append(button(label, controlKey(view.operationId, name), {
        onClick: (opener) => { void decide(view, name, opener); },
      })));
      item.append(actions);
    }
    if (state.review?.operationId === view.operationId && view.section === 'attention') item.append(reviewSection(view));
    if (view.technical.length > 0) {
      const details = el(document, 'details', { className: 'processing-recovery-entry-technical' });
      details.append(el(document, 'summary', { text: 'Technical details' }));
      const list = el(document, 'dl');
      view.technical.forEach(({ label, value }) => list.append(el(document, 'dt', { text: label }), el(document, 'dd', { text: value })));
      details.append(list);
      item.append(details);
    }
    return item;
  }

  function placeholder(text) {
    return el(document, 'li', { className: 'processing-recovery-entry processing-recovery-entry--empty', text });
  }

  function render() {
    const summary = node('summary');
    const view = state.view;
    if (summary) {
      const content = view
        ? presentNativeRecoverySummary(view, { readOnly })
        : (state.loading || !state.loadFailed
          ? { tone: 'info', paragraphs: [NATIVE_RECOVERY_MESSAGES.loading] }
          : { tone: 'error', paragraphs: [NATIVE_RECOVERY_MESSAGES.loadFailed] });
      summary.className = `notice notice--${content.tone} processing-recovery-summary`;
      summary.replaceChildren(...content.paragraphs.map((text) => el(document, 'p', { text })));
    }
    const unadopted = presentUnadoptedLegacy(view);
    const notice = node('unadopted');
    notice?.replaceChildren(...(unadopted?.paragraphs ?? []).map((text) => el(document, 'p', { text })));
    setVisible(notice, unadopted !== null);
    const entries = view?.entries || [];
    const attention = entries.filter((entry) => ATTENTION_STANDINGS.has(entry.standing));
    const history = entries.filter((entry) => !ATTENTION_STANDINGS.has(entry.standing));
    // Entry controls are rebuilt on every render: a focused one hands focus
    // to its replacement, or parks it on its list while that is disabled.
    const focused = document.activeElement;
    const focusedKey = focused && root.contains?.(focused) ? focused.getAttribute?.('data-recovery-control') : null;
    const focusedList = focusedKey && node('history')?.contains?.(focused) ? node('history') : node('list');
    node('list')?.replaceChildren(...(view && attention.length === 0
      ? [placeholder(unadopted ? 'No listed record needs a decision.' : 'Nothing needs attention.')] : attention.map(renderEntry)));
    node('history')?.replaceChildren(...(view && history.length === 0
      ? [placeholder('No unacknowledged recovery history.')] : history.map(renderEntry)));
    if (focusedKey && document.activeElement !== focused) {
      const replacement = controlNamed(focusedKey);
      (replacement && !replacement.disabled ? replacement : focusedList)?.focus?.({ preventScroll: true });
    }
    const idle = state.busy === null && !state.loading;
    const check = node('check');
    setVisible(check, Boolean(view && presentNativeRecoverySummary(view).showCheck));
    setButtonBusy(check, state.busy === 'check', { busyLabel: 'Checking…', idleLabel: 'Check again' });
    setDisabled(check, !idle);
    const moreButton = node('more');
    setVisible(moreButton, Boolean(view?.next));
    setDisabled(moreButton, !idle);
    if (state.loading || state.busy) root.setAttribute('aria-busy', 'true');
    else root.removeAttribute('aria-busy');
  }

  // The control an action began from, or the nearest stable place once it
  // is gone or disabled: the list it was in, else the dialog's Close.
  // Only while focus has not moved on to something else meanwhile.
  function restoreFocus() {
    const intent = state.focus;
    state.focus = null;
    if (!intent) return;
    // Focus left on <body> (its control was removed) or parked on a list
    // while its control was disabled; anywhere else it was moved on purpose.
    const active = document.activeElement;
    const parked = !active || active === document.body || active === node('list') || active === node('history');
    if (!parked) return;
    const usable = (target) => target && !target.disabled && !target.hidden;
    const target = [intent.control ? node(intent.control) : controlNamed(intent.key), intent.fallback ? controlNamed(intent.fallback) : null]
      .find(usable);
    if (target) {
      target.focus?.({ preventScroll: true });
      return;
    }
    const list = node('list');
    const fallback = list?.querySelector('[data-recovery-entry]') ? list
      : Array.from(root.querySelectorAll('[data-dialog-close]')).at(-1) || list;
    fallback?.focus?.({ preventScroll: true });
  }

  /**
   * Runs one action at a time. `run` returns the message to show and, for
   * Check again, the job whose reports the next listing shows. Every action
   * ends with a fresh records-only listing, whatever its result; `reload:
   * false` omits it unless the failure says the listed records are outdated.
   */
  async function perform(name, focus, run, { reload = true } = {}) {
    if (state.busy || state.loading) return;
    state.busy = name;
    state.focus = focus;
    error('');
    status(NATIVE_BUSY[name] || '');
    render();
    let message = '';
    let failure = '';
    let unreadFailure = '';
    let reportsOf = null;
    let stale = false;
    let settle = null;
    try {
      ({ message = '', reportsOf = null, stale = false, settle = null } = (await run()) || {});
    } catch (err) {
      failure = nativeRecoveryErrorMessage(err);
      unreadFailure = nativeRecoveryErrorMessage(err, undefined, { listRead: false });
      stale = err?.code === 'RECOVERY_CONFIRMATION_STALE';
      if (['RECOVERY_DECISION_UNAVAILABLE', 'RECOVERY_DATABASE_CHANGED'].includes(err?.code)) state.review = null;
    }
    state.busy = null;
    status(failure ? '' : message);
    error(unreadFailure);
    if (stale) await refreshReview();
    if (reload || failure !== unreadFailure) await load({ reportsOf });
    else render();
    // The action's own failure stays the main message: the listing that
    // follows neither replaces nor clears it (an interrupted outcome stays
    // unknown).
    if (failure) error(state.loadFailed ? `${unreadFailure} ${NATIVE_RECOVERY_MESSAGES.loadFailed}` : failure);
    // A result only the records read afterwards can tell. Text that stays the
    // same is not written again, which would announce it twice.
    const told = settle && !failure && !state.loadFailed ? settle(state.view) : message;
    if (told !== message) status(told);
    if (state.focus === focus) restoreFocus();
  }

  const post = (action, body) => request(recoveryUrl(projectId, action), {
    method: 'POST', body: { database: state.view?.database, ...body },
  });

  // A result worded by `text`, first without and then with the records read after it.
  const resultOf = (operationId, text) => ({
    message: text(null),
    settle: (view) => text({ record: nativeRecoveryRecordStanding(view, operationId) }),
  });

  // A scan synchronized the asset index, whatever recovery settled of it.
  async function reconcile(action, body) {
    const outcome = await post(action, body);
    if (outcome.scan) deps.refreshAssets(document);
    return outcome;
  }

  function check() {
    return perform('check', { control: 'check' }, async () => {
      const { job } = await post('check', {});
      return { ...resultOf(null, (read) => nativeCheckMessage(job, read)), reportsOf: job?.state === 'succeeded' ? job.id : null };
    });
  }

  async function obligationsOf(operationId, decision) {
    const query = `database=${encodeURIComponent(state.view.database)}&operation=${encodeURIComponent(operationId)}&decision=${decision}`;
    const { digest, obligations } = await request(`${recoveryUrl(projectId, 'obligations')}?${query}`);
    return { operationId, decision, digest, obligations: Array.isArray(obligations) ? obligations : [] };
  }

  // After a stale confirmation: the decision's current list, if it is still available.
  async function refreshReview() {
    const review = state.review;
    if (!review) return;
    try {
      state.review = await obligationsOf(review.operationId, review.decision);
    } catch {
      state.review = null;
    }
  }

  function decide(view, name, opener) {
    const key = controlKey(view.operationId, name);
    switch (name) {
      case 'acknowledge':
        return perform('acknowledge', { key }, async () => {
          const { job } = await post('acknowledge', { operationId: view.operationId });
          return resultOf(view.operationId, (read) => nativeDecisionMessage('acknowledge', job, read));
        });
      case 'rescan':
        return perform('rescan', { key }, async () => {
          const outcome = await reconcile('reconcile', { operationId: view.operationId });
          return resultOf(view.operationId, (read) => nativeReconciliationMessage('rescan', outcome, read));
        });
      case 'accept_current_files':
        return confirmed(opener, {
          title: 'Accept current files?',
          message: 'CreatorCrate rescans the whole project and, only if every file can be reconciled, accepts the project\'s current files as correct. Nothing is restored, moved or deleted. If any file cannot be reconciled, nothing is accepted and processing stays restricted.',
          confirmLabel: 'Accept current files',
        }, () => perform('accept_current_files', { key }, async () => {
          const outcome = await reconcile('reconcile', { operationId: view.operationId, acceptCurrentFiles: true });
          return resultOf(view.operationId, (read) => nativeReconciliationMessage('accept_current_files', outcome, read));
        }));
      case 'keep':
        // A native operation's Keep names no list; an adopted one confirms what it relinquishes.
        if (view.origin === 'native') {
          return confirmed(opener, {
            title: 'Leave files and stop tracking?',
            message: `CreatorCrate stops tracking this ${view.title} recovery and leaves its files exactly as they are. Nothing is restored, moved or deleted, and the paths it protected are released.`,
            confirmLabel: 'Leave files and stop tracking',
          }, () => perform('keep', { key }, async () => {
            const { job } = await post('keep', { operationId: view.operationId });
            return resultOf(view.operationId, (read) => nativeDecisionMessage('keep', job, read));
          }));
        }
        return review(view, 'keep', key);
      case 'accept_current_situation':
        return review(view, 'accept', key);
      default:
        return undefined;
    }
  }

  // Every obligation is listed in the entry before the decision can be confirmed.
  function review(view, decision, key) {
    return perform('review', { key: controlKey(view.operationId, 'confirm'), fallback: key }, async () => {
      state.review = await obligationsOf(view.operationId, decision);
      return { message: `Review the ${plural(state.review.obligations.length, 'affected item')} listed under ${view.title}, then confirm.` };
    }, { reload: false });
  }

  function confirmReviewed(view, opener) {
    const review = state.review;
    if (!review || review.operationId !== view.operationId) return undefined;
    const count = plural(review.obligations.length, 'listed item');
    const keep = review.decision === 'keep';
    const action = keep ? 'keep' : 'accept_current_situation';
    return confirmed(opener, keep ? {
      title: 'Leave files and stop tracking?',
      message: `CreatorCrate stops tracking this ${view.title} recovery. The ${count} stay exactly as they are: nothing is restored, moved or deleted, and they are no longer protected or tracked.`,
      confirmLabel: 'Leave files and stop tracking',
    } : {
      title: 'Accept current situation?',
      message: `CreatorCrate accepts the ${count} of this ${view.title} recovery as they stand. Missing or uncertain data is not restored, nothing is registered as successful and no files are deleted. CreatorCrate then rescans the affected paths; this settles only if the rescan reconciles all of them.`,
      confirmLabel: 'Accept current situation',
    }, () => perform(action, { key: controlKey(view.operationId, action) }, async () => {
      // The confirmation names exactly the list reviewed: native recovery
      // refuses it if that list is no longer the current one.
      const digest = review.digest;
      if (keep) {
        const { job } = await post('keep', { operationId: view.operationId, obligations: digest });
        const stale = nativeRecoveryRefusalIsStale(job);
        if (job?.state === 'succeeded') state.review = null;
        return { ...resultOf(view.operationId, (read) => nativeDecisionMessage('keep', job, read)), stale };
      }
      const outcome = await reconcile('accept-current-situation', { operationId: view.operationId, obligations: digest });
      const stale = nativeRecoveryRefusalIsStale(outcome.request);
      if (!stale) state.review = null;
      return { ...resultOf(view.operationId, (read) => nativeReconciliationMessage('accept_current_situation', outcome, read)), stale };
    }));
  }

  function dispose(view, item, opener) {
    const copy = item.copy ? `the recovery copy ${item.copy} kept for ${item.path}` : `the recovery copy of ${item.path}`;
    return confirmed(opener, {
      title: 'Delete recovery copy?',
      message: `CreatorCrate deletes ${copy}, only after confirming it is still the copy it recorded. If it cannot confirm that, nothing is removed. A deleted copy cannot be recovered.`,
      confirmLabel: 'Delete recovery copy',
      destructive: true,
    }, () => perform('dispose', { key: controlKey(view.operationId, 'dispose', item.ordinal) }, async () => {
      // A legacy copy is confirmed by its path and recorded name; a native
      // retained original by the disposal its recorded kind admits.
      const target = view.origin === 'legacy'
        ? { path: item.path, stage: item.copy }
        : { mode: DISPOSAL_MODES[item.retainedKind] };
      const { job } = await post('dispose', { operationId: view.operationId, ordinal: item.ordinal, ...target });
      if (job?.state !== 'succeeded') return resultOf(view.operationId, (read) => unsettledText(job, 'Delete recovery copy', 'dispose', read));
      const conditions = Array.isArray(job.result?.conditions) ? job.result.conditions : [];
      if (conditions.some((condition) => conditionParts(condition)[0] === 'unauthorized')) {
        return { message: 'CreatorCrate could not confirm the copy is its own, so it was not removed.' };
      }
      return {
        message: 'Delete recovery copy finished, but the current records could not be read to show whether the copy remains.',
        // The result does not say whether the copy was removed or was found
        // already gone, nor why one that remains was kept: only whether the
        // records afterwards still hold it is reported.
        settle: (current) => {
          const remains = nativeRecoveryCopyRemains(current, view.operationId, item);
          if (remains === null) return 'Delete recovery copy finished. Show more to see whether the copy remains.';
          return remains ? 'Recovery copy remains unresolved.' : 'Recovery copy is no longer present.';
        },
      };
    }));
  }

  async function confirmed(opener, options, proceed) {
    if (state.busy || state.loading) return;
    const answer = await deps.confirm(document, { opener, destructive: false, ...options });
    if (answer) await proceed();
  }

  // A reopened dialog shows only what the new listing says, not an earlier action's message.
  function opened() {
    if (state.busy) return undefined;
    status('');
    error('');
    state.review = null;
    return load();
  }

  return { load, opened, check, more, state, readOnly };
}

/**
 * @param {Document} scope
 * @param {{ fetch?: Function, openDialog?: Function, refreshAssets?: Function, confirm?: Function }} [deps]
 */
export function enhanceProcessingRecoveryDetails(scope = globalThis.document, deps = {}) {
  const document = scope?.nodeType === 9 ? scope : scope?.ownerDocument || globalThis.document;
  const root = document?.querySelector?.('[data-recovery-details]');
  if (!root || isEnhancementBound(root, 'processingRecoveryDetailsBound')) return null;
  markEnhancementBound(root, 'processingRecoveryDetailsBound');
  const resolved = {
    fetch: deps.fetch || ((...args) => globalThis.fetch(...args)),
    openDialog: deps.openDialog || openAppDialogById,
    refreshAssets: deps.refreshAssets || ((doc) => {
      try { refreshProjectAssetsLiveRegion(doc); } catch { /* the scan itself succeeded */ }
    }),
    confirm: deps.confirm || requestAppConfirmation,
  };
  const controller = createNativeController(document, root, resolved);
  // Opening reads the records again and never inspects storage.
  document.addEventListener('click', (event) => {
    const trigger = event.target?.closest?.(`[data-dialog-open="${RECOVERY_DETAILS_DIALOG_ID}"]`);
    if (!trigger) return;
    if (!document.getElementById?.(RECOVERY_DETAILS_DIALOG_ID)?.__creatorCrateAppDialogState) {
      event.preventDefault?.();
      resolved.openDialog(document, RECOVERY_DETAILS_DIALOG_ID, trigger);
    }
    void controller.opened();
  });
  document.addEventListener(RECOVERY_DETAILS_SYNC_EVENT, () => {
    if (!controller.state.busy) void controller.load();
  });
  root.querySelector('[data-recovery-details-check]')?.addEventListener('click', (event) => {
    event?.preventDefault?.();
    void controller.check();
  });
  root.querySelector('[data-recovery-details-more]')?.addEventListener('click', (event) => {
    event?.preventDefault?.();
    void controller.more();
  });
  // One records-only read decides whether the page advertises Recovery Details.
  void controller.load();
  return controller;
}
