// L3 web integration of native category management: the translation of the worker's retained
// category summaries into the existing refusals and truthful native outcomes, and the keyed
// disabled creation's native delivery through the orchestrator (verification without any ledger
// transaction, presentation of the worker's decision). The worker side is the native crate's own
// tests; the connected application path is verified against the real worker separately (DBF-L3-WP3
// connected verification). These are response-contract tests over a stand-in processing client.
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { openDatabase, closeDatabase, runMigrations } from '../src/db.js';
import { createCreationOperationRepository } from '../src/data/creation-operation-repository.js';
import { createCreationOperationService } from '../src/services/creation-operation-service.js';
import {
  CreationAdapterContractError,
  createCreationOperationOrchestrator,
} from '../src/services/creation-operation-orchestrator.js';
import {
  createProjectAssetCategoryCreationAdapters,
  PROJECT_DISABLED_CATEGORY_CREATE_OPERATION as TYPE,
} from '../src/services/project-asset-category-creation-operations.js';
import { createNativeCategoryManagement, NativeCategoryOutcomeError } from '../src/services/native-category-management.js';
import { NativeProcessingError, categoryAddGrant } from '../src/native/processing-client.js';
import {
  AssetCategoryNotFoundError, ProjectArchivedError, ProjectAssetCategoryError,
} from '../src/services/project-asset-category-service.js';
import { AssetCategoryValidationError } from '../src/services/asset-category-validation.js';
import { ProjectNotFoundError } from '../src/services/project-service.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));

function stand(summaries) {
  const calls = [];
  const next = (kind) => {
    const value = summaries[kind].shift();
    if (value instanceof Error) throw value;
    return value;
  };
  return {
    calls,
    processing: {
      async manageCategoryCatalogue(request) { calls.push(['catalogue', request]); return next('catalogue'); },
      async createCategoryDirectory(request) { calls.push(['create', request]); return next('create'); },
    },
  };
}

function management(summaries, { category = { id: 7, directory_slug: 'art' }, project = { id: 1, status: 'tbd' } } = {}) {
  const logged = [];
  const s = stand(summaries);
  const native = createNativeCategoryManagement({
    processing: s.processing,
    projects: { findById: () => project },
    categories: { findProjectCategoryById: () => category, listProjectCategories: () => [1, 2, 3] },
    applicationLogger: { info: (record) => logged.push(record.event) },
  });
  return { native, calls: s.calls, logged };
}

const created = (over = {}) => ({
  mode: 'add', category_id: 9, operation_id: 'a'.repeat(32), outcome: 'created', directory: 'created', compensation: null,
  changed: null, refusal: null, fields: [], reason: null, detail: null, phase: 'settled', transition: null, failure: null, ...over,
});

async function rejection(promise) {
  try {
    await promise;
  } catch (error) {
    return error;
  }
  throw new Error('expected a rejection');
}

describe('native category management: physical outcomes (category_create)', () => {
  it('a registered Add returns its category and records one creation activity', async () => {
    const { native, calls, logged } = management({ create: [created()] });
    expect(await native.add(1, { displayName: ' A ', directorySlug: 'a' })).toEqual({ categoryId: 9 });
    expect(calls[0][1]).toEqual({ projectId: 1, target: { mode: 'add', displayName: ' A ', slug: 'a' } });
    expect(logged).toEqual(['asset_category.created']);
  });

  it('lone surrogates reach the worker as U+FFFD; non-text fields as empty text', async () => {
    const { native, calls } = management({ create: [created()] });
    await native.add(1, { displayName: 'a\ud800', directorySlug: ['x'] });
    expect(calls[0][1].target).toEqual({ mode: 'add', displayName: 'a�', slug: '' });
  });

  it('an unregistered or unrecorded creation is unfinished, never a success', async () => {
    for (const outcome of ['unregistered', 'unrecorded']) {
      const { native, logged } = management({ create: [created({ outcome, phase: 'registering' })] });
      const error = await rejection(native.add(1, { displayName: 'A', directorySlug: 'a' }));
      expect(error).toBeInstanceOf(NativeCategoryOutcomeError);
      expect(error.notice).toBe('category_create_unsettled');
      expect(error.outcome).toMatchObject({ outcome, directory: 'created', phase: 'registering' });
      expect(logged).toEqual([]);
    }
  });

  it('an uncertain creation is unconfirmed', async () => {
    const { native } = management({ create: [created({ outcome: 'uncertain', directory: 'uncertain', phase: 'executing' })] });
    expect((await rejection(native.add(1, { displayName: 'A', directorySlug: 'a' }))).notice).toBe('category_create_unconfirmed');
  });

  it('a refusal is clean only once its directory is untouched or its removal recorded and settled', async () => {
    // Reachable registration-refusal standings: `category::creation::{disposition, established,
    // transition}` over the shared cleanup's `Compensation` and `End`. A settled end leaves no
    // transition; a recording that did not commit (or may have) is the transition, with the phase
    // the last committed write left (`cleanup`).
    const cases = [
      // Removed, its recording certainly not committed: the path stays protected.
      [{ directory: 'compensated', compensation: 'unrecorded', phase: 'cleanup', transition: 'unrecorded' }, 'category_create_removal_unrecorded'],
      // Removed, its recording may have committed: no protection or recording failure is claimed.
      [{ directory: 'compensated', compensation: 'unrecorded', phase: 'cleanup', transition: 'uncertain' }, 'category_create_removed_unconfirmed'],
      // Removed and recorded, the overall settlement not finished.
      [{ directory: 'compensated', compensation: 'recorded', phase: 'cleanup', transition: null }, 'category_create_removed_unsettled'],
      // Removed and recorded, a later write that may have settled it unconfirmed.
      [{ directory: 'compensated', compensation: 'recorded', phase: 'cleanup', transition: 'uncertain' }, 'category_create_removed_unconfirmed'],
      [{ directory: 'kept', compensation: 'not_applied', phase: 'attention' }, 'category_create_refused_unsettled'],
      [{ directory: 'kept', compensation: null, phase: 'cleanup' }, 'category_create_refused_unsettled'],
      // An issued removal whose outcome is not known.
      [{ directory: 'uncertain', compensation: 'unanswered', phase: 'cleanup' }, 'category_create_removal_uncertain'],
      [{ directory: 'uncertain', compensation: 'unrecorded', phase: 'cleanup', transition: 'unrecorded' }, 'category_create_removal_uncertain'],
      [{ directory: 'uncertain', compensation: 'recorded', phase: 'attention' }, 'category_create_removal_uncertain'],
      // Settled with no removal issued (`NotIssued` under a settled end): no disposition established.
      [{ directory: 'uncertain', compensation: null, phase: 'settled' }, 'category_create_folder_unestablished'],
    ];
    for (const [standing, notice] of cases) {
      const { native, logged } = management({ create: [created({ outcome: 'refused', refusal: 'slug_taken', ...standing })] });
      const error = await rejection(native.add(1, { displayName: 'A', directorySlug: 'a' }));
      expect(error).toBeInstanceOf(NativeCategoryOutcomeError);
      expect(error.notice, JSON.stringify(standing)).toBe(notice);
      // A conflict refusal stays the worker's authoritative business decision.
      expect(error.status, JSON.stringify(standing)).toBe(409);
      expect(error.outcome).toMatchObject({ refusal: 'slug_taken', directory: standing.directory, compensation: standing.compensation });
      expect(logged).toEqual([]);
    }
    const { native } = management({
      create: [created({ outcome: 'refused', refusal: 'not_registered', directory: 'compensated', compensation: 'recorded', phase: 'settled' })],
    });
    const error = await rejection(native.add(1, { displayName: 'A', directorySlug: 'a' }));
    expect(error).toBeInstanceOf(ProjectAssetCategoryError);
    expect(error.code).toBe('NATIVE_NOT_COMMITTED');
  });

  it('business refusals keep the existing refusal classes and field messages', async () => {
    const refused = (refusal, extra = {}) => created({ outcome: 'refused', refusal, directory: null, phase: null, ...extra });
    const { native } = management({
      create: [
        refused('invalid', { fields: [{ field: 'displayName', message: 'Display name is required.' }] }),
        refused('slug_taken'), refused('exists'), refused('in_use'), refused('archived'), refused('project_missing'),
      ],
    });
    const add = () => native.add(1, { displayName: 'A', directorySlug: 'a' });
    const invalid = await rejection(add());
    expect(invalid).toBeInstanceOf(AssetCategoryValidationError);
    expect(invalid.errors).toEqual({ displayName: 'Display name is required.' });
    expect((await rejection(add())).code).toBe('SLUG_CONFLICT');
    expect((await rejection(add())).code).toBe('DESTINATION_OCCUPIED');
    expect((await rejection(add())).code).toBe('DIRECTORY_IN_USE');
    expect(await rejection(add())).toBeInstanceOf(ProjectArchivedError);
    expect(await rejection(add())).toBeInstanceOf(ProjectNotFoundError);
  });

  it('an enablement names its exact target and records its activity only when the worker changed it', async () => {
    const { native, calls, logged } = management({
      create: [created({ mode: 'enable', outcome: 'enabled', directory: 'existing', changed: false, phase: null }),
        created({ mode: 'enable', outcome: 'enabled', changed: true })],
    });
    expect(await native.setEnabled(1, 7, true)).toEqual({ changed: false });
    expect(calls[0][1]).toEqual({ projectId: 1, target: { mode: 'enable', categoryId: 7, slug: 'art' } });
    expect(logged).toEqual([]);
    expect(await native.setEnabled(1, 7, true)).toEqual({ changed: true });
    expect(logged).toEqual(['asset_category.enabled']);
  });

  it('a missing category is refused before any native work (archived first, as the service ordered it)', async () => {
    const missing = management({ create: [] }, { category: null });
    expect(await rejection(missing.native.setEnabled(1, 7, true))).toBeInstanceOf(AssetCategoryNotFoundError);
    const archived = management({ create: [] }, { category: null, project: { id: 1, status: 'archived', archived_at: '2026-01-01' } });
    expect(await rejection(archived.native.setEnabled(1, 7, true))).toBeInstanceOf(ProjectArchivedError);
    expect(missing.calls.length + archived.calls.length).toBe(0);
  });
});

describe('native category management: catalogue decisions (category_catalogue)', () => {
  const committed = (over = {}) => ({ operation: 'rename', outcome: 'committed', refusal: null, fields: null, changed: true, ...over });

  it('an uncertain decision is reported unknown and never delivered again', async () => {
    const { native, calls } = management({ catalogue: [committed({ outcome: 'uncertain', changed: null })] });
    const error = await rejection(native.move(1, 7, 'up'));
    expect(error.notice).toBe('category_outcome_unknown');
    expect(calls).toHaveLength(1);
  });

  it('failed and stopped decisions are not committed; refusals keep their classes', async () => {
    const { native } = management({
      catalogue: [committed({ outcome: 'failed' }), committed({ outcome: 'stopped' }),
        committed({ outcome: 'refused', refusal: 'category_not_found' }),
        committed({ outcome: 'refused', refusal: 'project_archived' }),
        committed({ outcome: 'refused', refusal: 'invalid', fields: { orderedCategoryIds: 'Reorder input must not contain duplicate IDs.' } })],
    });
    expect((await rejection(native.rename(1, 7, 'x'))).code).toBe('NATIVE_NOT_COMMITTED');
    expect((await rejection(native.rename(1, 7, 'x'))).code).toBe('NATIVE_NOT_COMMITTED');
    expect(await rejection(native.rename(1, 7, 'x'))).toBeInstanceOf(AssetCategoryNotFoundError);
    expect(await rejection(native.reorder(1, [1]))).toBeInstanceOf(ProjectArchivedError);
    expect((await rejection(native.reorder(1, [1, 1]))).errors).toEqual({ orderedCategoryIds: 'Reorder input must not contain duplicate IDs.' });
  });

  it('delivery failures tell nothing changed from an unknown outcome', async () => {
    const { native } = management({
      catalogue: [
        new NativeProcessingError('native_busy', 'busy'),
        new NativeProcessingError('native_unavailable', 'gone'),
        new NativeProcessingError('not_executed', 'did not run'),
        new NativeProcessingError('outcome_unknown', 'lost'),
        null,
      ],
    });
    const rename = () => native.rename(1, 7, 'x');
    expect((await rejection(rename())).notice).toBe('category_native_busy');
    expect((await rejection(rename())).notice).toBe('category_native_unavailable');
    expect((await rejection(rename())).notice).toBe('category_native_unavailable');
    expect((await rejection(rename())).notice).toBe('category_outcome_unknown');
    expect((await rejection(rename())).notice).toBe('category_outcome_unknown');
  });

  it('activity follows the worker\'s changed field; a preference reports what was stored', async () => {
    const { native, logged } = management({
      catalogue: [committed({ changed: false }), committed({ operation: 'disable', changed: true }),
        committed({ operation: 'reorder', changed: true, count: 4 }),
        committed({ operation: 'preference', changed: null, preference: { mode: 'category', category_id: 3 } })],
    });
    await native.rename(1, 7, 'same');
    await native.setEnabled(1, 7, false);
    await native.reorder(1, [4, 3, 2, 1]);
    expect(await native.setProjectPreference(1, 'category:3')).toEqual({ mode: 'category', categoryId: 3 });
    expect(logged).toEqual(['asset_category.disabled', 'asset_category.reordered']);
  });
});

describe('bounded Add grant and deterministic outcomes (DBF-L3-WP3-C1)', () => {
  it('the Add grant is the SHA-256 of the exact slug, the vector the worker checks, bounded for any slug', () => {
    expect(categoryAddGrant(7, 'wm')).toBe('category-create:7:1a6c21b2d495962c3f8cc9aae253669c33f781ca27a3d5474eeca4006e8abd98');
    expect(categoryAddGrant(7, 'wm')).not.toBe(categoryAddGrant(7, 'wm2'));
    expect(categoryAddGrant(7, 'wm')).not.toBe(categoryAddGrant(8, 'wm'));
    for (const slug of ['a'.repeat(255), 'b'.repeat(1025), 'c'.repeat(100_000)]) {
      const grant = categoryAddGrant(Number.MAX_SAFE_INTEGER, slug);
      expect(Buffer.byteLength(grant, 'utf8')).toBe(97);
    }
  });

  it('a refused request is not saved, never worker unavailability; a closed or lost worker stays unavailable', async () => {
    const refusedBy = (code) => new NativeProcessingError(code, 'refused');
    const notRun = (code) => new NativeProcessingError('not_executed', 'did not run', { cause: { code } });
    const { native } = management({
      create: [refusedBy('malformed_message'), refusedBy('unsupported_job'), refusedBy('invalid_request'),
        notRun('specification_too_large'), refusedBy('admission_closed'), refusedBy('native_unavailable'), notRun('engine_shutdown')],
    });
    const add = () => native.add(1, { displayName: 'A', directorySlug: 'a' });
    for (let i = 0; i < 4; i += 1) {
      const error = await rejection(add());
      expect(error).toBeInstanceOf(ProjectAssetCategoryError);
      expect(error.code).toBe('NATIVE_NOT_COMMITTED');
    }
    for (let i = 0; i < 3; i += 1) expect((await rejection(add())).notice).toBe('category_native_unavailable');
  });

  it('refusals and failures decided before anything was issued are definite "not saved", with no activity', async () => {
    const unissued = (over) => created({ operation_id: null, directory: null, phase: null, category_id: null, ...over });
    const { native, logged } = management({
      create: [
        unissued({ outcome: 'refused', refusal: 'unsupported', reason: 'invalid_path' }),
        unissued({ outcome: 'refused', refusal: 'malformed', detail: 'the specification names another target' }),
        unissued({ outcome: 'failed', reason: 'denied', failure: 'the project\'s storage could not be reached; nothing was changed' }),
        unissued({ mode: 'enable', category_id: 7, outcome: 'refused', refusal: 'unsupported', reason: 'invalid_path' }),
        unissued({ mode: 'enable', category_id: 7, outcome: 'failed', reason: null, failure: 'nothing was changed' }),
      ],
    });
    for (let i = 0; i < 3; i += 1) {
      const error = await rejection(native.add(1, { displayName: 'A', directorySlug: 'a' }));
      expect(error).toBeInstanceOf(ProjectAssetCategoryError);
      expect(error.code).toBe('NATIVE_NOT_COMMITTED');
    }
    for (let i = 0; i < 2; i += 1) expect((await rejection(native.setEnabled(1, 7, true))).code).toBe('NATIVE_NOT_COMMITTED');
    expect(logged).toEqual([]);
  });

  it('an adjacent move the worker reports unchanged records no activity', async () => {
    const { native, logged } = management({
      catalogue: [
        { operation: 'move', outcome: 'committed', refusal: null, fields: null, changed: false },
        { operation: 'move', outcome: 'committed', refusal: null, fields: null, changed: true },
      ],
    });
    expect(await native.move(1, 7, 'up')).toEqual({ changed: false });
    expect(logged).toEqual([]);
    expect(await native.move(1, 7, 'down')).toEqual({ changed: true });
    expect(logged).toEqual(['asset_category.reordered']);
  });
});

describe('unsettled creation: physical standing, business refusal and settlement apart (DBF-L3-QUAL-01-C1)', () => {
  // The summary DBF-L3-QUAL-01 reproduced during an actual SMB outage (logs/q04d-outage.log, q04):
  // the exclusive creation's enumeration failed before any mkdir (durable item not_applied) and the
  // private-workspace cleanup was still pending. `reason` and `detail` were not retained by that
  // evidence; the translation reads neither.
  const d1 = (over = {}) => created({
    category_id: null, operation_id: '6a250be77c0b74fb14377f5059bbe548', outcome: 'refused', refusal: null,
    directory: null, compensation: null, phase: 'cleanup', transition: null, ...over,
  });
  const add = (native) => native.add(1, { displayName: 'Outage', directorySlug: 'outage' });

  it('C01: the reproduced D-1 summary claims no created folder and no conflict, and keeps its native standing', async () => {
    const { native, logged } = management({ create: [d1()] });
    const error = await rejection(add(native));
    expect(error).toBeInstanceOf(NativeCategoryOutcomeError);
    expect(error.notice).toBe('category_create_unfinished');
    expect(error.status).toBe(500);
    expect(error.message).not.toMatch(/folder/);
    expect(error.outcome).toEqual({
      outcome: 'refused', operationId: '6a250be77c0b74fb14377f5059bbe548', directory: null, compensation: null,
      phase: 'cleanup', transition: null, refusal: null,
    });
    expect(logged).toEqual([]);
  });

  it('C02: a conflict refusal with unfinished settlement keeps its conflict status and refusal', async () => {
    // An exclusive mkdir refused as occupied (`exists`) whose cleanup is still pending: nothing of
    // this operation was created, and the refusal is authoritative.
    for (const refusal of ['exists', 'link', 'wrong_type', 'archived', 'slug_taken', 'in_use']) {
      const { native } = management({ create: [d1({ refusal })] });
      const error = await rejection(add(native));
      expect(error.notice).toBe('category_create_unfinished');
      expect(error.status, refusal).toBe(409);
      expect(error.outcome.refusal).toBe(refusal);
    }
  });

  it('C02: a non-conflict, missing-resource or unknown refusal with unfinished settlement is not 409', async () => {
    // Missing resources keep the recovery notice and native standing (500), not a 404 that drops them.
    for (const refusal of ['not_registered', 'changed', 'project_missing', 'category_missing', 'invalid', 'some_future_code']) {
      const { native } = management({ create: [d1({ refusal })] });
      const error = await rejection(add(native));
      expect(error).toBeInstanceOf(NativeCategoryOutcomeError);
      expect([error.notice, error.status], refusal).toEqual(['category_create_unfinished', 500]);
      expect(error.outcome.refusal).toBe(refusal);
    }
  });

  it('C02: settled missing-resource refusals keep their existing classes', async () => {
    const { native } = management({ create: [d1({ refusal: 'project_missing', phase: 'settled' }), d1({ refusal: 'category_missing', phase: 'settled' })] });
    expect(await rejection(add(native))).toBeInstanceOf(ProjectNotFoundError);
    expect(await rejection(add(native))).toBeInstanceOf(AssetCategoryNotFoundError);
  });

  it('C03: failed and stopped creations with unfinished settlement are non-business failures that claim no folder', async () => {
    const { native } = management({
      create: [
        d1({ outcome: 'stopped', detail: "the directory's creation was not issued: the session is retiring" }),
        d1({ outcome: 'failed', phase: 'executing', failure: "the directory's outcome is recorded, but its completion was not, so the operation's recovery completes it" }),
        d1({ outcome: 'failed', phase: 'cleanup', transition: 'unrecorded' }),
      ],
    });
    for (let i = 0; i < 3; i += 1) {
      const error = await rejection(add(native));
      expect(error.notice).toBe('category_create_unfinished');
      expect(error.status).toBe(500);
    }
  });

  it('C03: an unknown physical outcome stays unconfirmed, never a definite removal or non-application', async () => {
    const { native } = management({ create: [d1({ outcome: 'uncertain', directory: 'uncertain', phase: 'executing' })] });
    const error = await rejection(add(native));
    expect(error.notice).toBe('category_create_unconfirmed');
    expect(error.status).toBe(500);
  });

  it('C04: an enablement sharing the predicate is translated the same way', async () => {
    const { native, logged } = management({
      create: [d1({ mode: 'enable', category_id: 7 }), d1({ mode: 'enable', category_id: 7, refusal: 'changed', directory: 'kept', compensation: 'not_applied', phase: 'attention' })],
    });
    const first = await rejection(native.setEnabled(1, 7, true));
    expect([first.notice, first.status]).toEqual(['category_create_unfinished', 500]);
    const second = await rejection(native.setEnabled(1, 7, true));
    // `changed` is not a conflict: the kept folder is still named, without a 409.
    expect([second.notice, second.status]).toEqual(['category_create_refused_unsettled', 500]);
    expect(logged).toEqual([]);
  });

  it('C05: a settled refusal with nothing created is still a definite refusal, not an unfinished one', async () => {
    const { native } = management({ create: [d1({ phase: 'settled' }), d1({ refusal: 'slug_taken', phase: 'settled' })] });
    const unnamed = await rejection(add(native));
    expect(unnamed).toBeInstanceOf(ProjectAssetCategoryError);
    expect(unnamed.code).toBe('NATIVE_NOT_COMMITTED');
    expect((await rejection(add(native))).code).toBe('SLUG_CONFLICT');
  });

  it('C06: a settled operation with no removal issued neither claims a removal attempt nor unfinished settlement', async () => {
    const standingOf = { directory: 'uncertain', compensation: null, phase: 'settled', transition: null };
    const { native } = management({ create: [d1({ refusal: 'not_registered', ...standingOf })] });
    const error = await rejection(add(native));
    expect([error.notice, error.status]).toEqual(['category_create_folder_unestablished', 500]);
    expect(error.message).not.toMatch(/not settled|remov/);
    expect(error.outcome).toMatchObject({ refusal: 'not_registered', ...standingOf });
  });
});

describe('keyed disabled creation delivered natively (L3-D2)', () => {
  let tmpDir;
  let db;
  let orchestrator;
  let owner;
  const scope = 'project:1:asset-categories';
  const input = { displayName: ' Sketches ', directorySlug: 'sketches', enabled: '0', returnTo: '/projects/1/assets' };

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-native-category-'));
    db = openDatabase(path.join(tmpDir, 'creatorcrate.db'));
    runMigrations(db, MIGRATIONS_DIR);
    db.prepare("INSERT INTO projects (id, title, slug, status, project_type, project_dir) VALUES (1, 'P', 'p', 'tbd', 'images', 'p')").run();
    const repository = createCreationOperationRepository(db);
    const service = createCreationOperationService({ installationSecret: '5'.repeat(64), repository });
    orchestrator = createCreationOperationOrchestrator({
      db, repository, service, adapters: createProjectAssetCategoryCreationAdapters({ projectsRoot: tmpDir, completion: 'native' }),
    });
    owner = orchestrator.resolveOwnerKey({ auth: { enabled: false }, visitorSecret: 'visitor' });
  });

  afterEach(() => {
    try { closeDatabase(db); } catch { /* closed */ }
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  const issued = () => orchestrator.issue({ ownerKey: owner, operationType: TYPE, scope });
  const verify = (ticket, value = input) => orchestrator.verifyNativeDelivery({ ticket, ownerKey: owner, operationType: TYPE, scope, input: value });

  it('the natively completed type has no create(); the orchestrator never admits it', () => {
    const adapter = orchestrator.getAdapter(TYPE);
    expect(adapter.completion).toBe('native');
    expect(Object.hasOwn(adapter, 'create')).toBe(false);
    const { ticket } = issued();
    expect(() => orchestrator.deliver({ ticket, ownerKey: owner, operationType: TYPE, scope, input })).toThrow(CreationAdapterContractError);
  });

  it('verification reads and writes no ledger row and hands the exact verified claims, fingerprint and intent', async () => {
    const { ticket, operationId } = issued();
    const before = db.prepare('SELECT state, payload_fingerprint FROM creation_operations WHERE operation_id = ?').get(operationId);
    const verified = verify(ticket);
    expect(verified.disposition).toBe('verified');
    expect(db.prepare('SELECT state, payload_fingerprint FROM creation_operations WHERE operation_id = ?').get(operationId)).toEqual(before);
    let delivered;
    const disposition = await orchestrator.completeNatively(verified.delivery, async (d) => {
      delivered = d;
      expect(db.inTransaction).toBe(false);
      return { disposition: 'committed', replayed: false, result: { state: 'available', id: 5, record: { id: 5, project_id: 1, display_name: 'Sketches', display_order: 3, enabled: false } } };
    });
    expect(delivered.claims).toMatchObject({ operationId, ownerKey: owner, operationType: TYPE, targetScope: scope, capability: 'deliver' });
    expect(delivered.fingerprint).toMatchObject({ version: 1 });
    expect(delivered.fingerprint.digest).toMatch(/^[0-9a-f]{64}$/);
    expect(delivered.intent).toEqual({ displayName: ' Sketches ', directorySlug: 'sketches', enabled: false });
    expect(Object.isFrozen(delivered.intent)).toBe(true);
    expect(disposition).toMatchObject({
      disposition: 'committed', replayed: false,
      result: { state: 'available', result: { id: 5, projectId: 1, displayName: 'Sketches', directorySlug: 'sketches', enabled: false } },
    });
  });

  it('transport-only fields do not alter the fingerprint; the submitted values do', async () => {
    const digests = [];
    for (const value of [input, { ...input, returnTo: '/elsewhere' }, { ...input, displayName: 'Sketches' }]) {
      const verified = verify(issued().ticket, value);
      await orchestrator.completeNatively(verified.delivery, async (d) => { digests.push(d.fingerprint.digest); return { disposition: 'not-found' }; });
    }
    expect(digests[0]).toBe(digests[1]);
    expect(digests[2]).not.toBe(digests[0]);
  });

  it('a historical result is presented only through the identity-paired reader, never from the intent', async () => {
    const verified = verify(issued().ticket);
    const disposition = await orchestrator.completeNatively(verified.delivery, async () => ({
      disposition: 'historical', state: 'committed', result: { state: 'available', id: 5, record: { id: 5, project_id: 1, display_name: 'X', enabled: false } },
    }));
    expect(disposition).toMatchObject({ disposition: 'historical', executable: false, result: { state: 'deleted' } });
  });

  it('a first rejection carries its field messages; a replayed one does not', async () => {
    const fields = { directorySlug: 'A category with this directory slug already exists in this project.' };
    const first = await orchestrator.completeNatively(verify(issued().ticket).delivery, async () => ({
      disposition: 'rejected', replayed: false, outcomeCode: 'CATEGORY_SLUG_TAKEN', fields,
    }));
    expect(first).toMatchObject({ disposition: 'rejected', replayed: false, outcomeCode: 'CATEGORY_SLUG_TAKEN', fields });
    const replay = await orchestrator.completeNatively(verify(issued().ticket).delivery, async () => ({
      disposition: 'rejected', replayed: true, outcomeCode: 'CATEGORY_SLUG_TAKEN', fields,
    }));
    expect(replay.fields).toBeNull();
  });

  it('native failures are told apart: not committed, never admitted, busy, unknown', async () => {
    const outcome = async (value) => orchestrator.completeNatively(verify(issued().ticket).delivery, async () => {
      if (value instanceof Error) throw value;
      return value;
    });
    expect((await outcome({ disposition: 'execution-failed' })).disposition).toBe('execution-failed');
    expect((await outcome({ disposition: 'admission-failed' })).disposition).toBe('execution-failed');
    expect((await outcome({ disposition: 'not-run' })).disposition).toBe('execution-failed');
    expect((await outcome({ disposition: 'busy' })).disposition).toBe('contention');
    expect((await outcome({ disposition: 'unavailable' })).disposition).toBe('unavailable');
    expect((await outcome({ disposition: 'outcome-unknown' })).disposition).toBe('outcome-unknown');
    expect((await outcome(new Error('lost'))).disposition).toBe('outcome-unknown');
  });

  it('the native management maps the worker\'s keyed summary to the ledger outcome', async () => {
    const { native, calls } = management({
      catalogue: [{
        operation: 'create_disabled', outcome: 'committed', fields: null,
        category: { id: 5, project_id: 1, display_name: 'Sketches', display_order: 3, enabled: false },
        keyed: { operation_id: 'o', disposition: 'committed', newly_bound: true, replayed: false, state: 'committed', outcome_code: null, result: { state: 'available', category_id: 5 } },
      }, new NativeProcessingError('outcome_unknown', 'lost'), new NativeProcessingError('not_executed', 'x')],
    });
    const verified = { claims: { operationId: 'o', generation: 'g', ownerKey: 'k', operationType: TYPE, targetScope: scope, admissionDeadline: 1, capability: 'deliver' }, fingerprint: { version: 1, digest: 'd' }, intent: { displayName: 'S', directorySlug: 's' } };
    expect(await native.createDisabled(1, verified, { ticket: 'original-ticket' })).toMatchObject({
      disposition: 'committed', replayed: false, result: { state: 'available', id: 5, record: { id: 5 } },
    });
    // The request's exact original ticket and canonical intent are the
    // creation its own native authority must bind.
    expect(calls[0][1].creation).toEqual({
      ticket: 'original-ticket', operationType: TYPE, targetScope: scope, displayName: 'S', directorySlug: 's',
    });
    expect(await native.createDisabled(1, verified)).toEqual({ disposition: 'outcome-unknown' });
    expect(await native.createDisabled(1, verified)).toEqual({ disposition: 'not-run' });
  });
});
