// The application's client of the index of generated images, over the stand-in
// the other tests use and over CreatorCrate Core itself: both give the same
// answers, so what the other tests establish holds over Core as well.
import {
  afterEach, beforeEach, describe, expect, it, vi,
} from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase, databaseGeneration } from '../src/db.js';
import { createGeneratedImagePublicationClient } from '../src/native/generated-image-publication-client.js';
import { nativeJobChannel } from '../src/native/job-delivery.js';
import { PUBLICATION_CHANGE, PUBLICATION_READ, WorkerErrorResponse, readReadResult } from '../src/native/worker-protocol.js';
import { bundledWorkerPath, startNativeWorker } from '../src/native/worker-supervisor.js';
import { InvalidGeneratedImagePublicationError } from '../src/services/generated-image-publication.js';
import { openTestDatabase } from './helpers/database.js';
import {
  BACKFILL_OUTCOMES, GENERATED_IMAGE_PUBLICATION_LIFECYCLE_KEY, lifecycleRecords, publicationsOf, regenerationRecord,
} from './helpers/generated-image-publications.js';
import { GENERATED_IMAGE_REBUILD_KEY, imagePolicyOf, rebuildQueue, rebuildRecords, setImagePolicy } from './helpers/rebuild-queue.js';

const REVISION_A = '0123456789abcdef';
const REVISION_B = 'fedcba9876543210';
const supported = process.platform === 'linux' && bundledWorkerPath() !== null;

describe.each([['the stand-in', false], ['CreatorCrate Core', true]])('the index of generated images over %s', (_name, core) => {
  let tmpDir;
  let db;
  let worker;
  let index;
  let projectId;
  let assetId;
  let otherProjectId;

  beforeEach(async (context) => {
    if (core && !supported) context.skip();
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-generated-publication-index-'));
    const file = path.join(tmpDir, 'test.db');
    db = openTestDatabase(file);
    if (core) {
      fs.mkdirSync(path.join(tmpDir, 'projects'));
      worker = await startNativeWorker({
        executable: bundledWorkerPath(),
        production: { database: { path: file, generation: databaseGeneration(db) }, projectsRoot: path.join(tmpDir, 'projects') },
      });
      index = createGeneratedImagePublicationClient({ connection: worker, generation: databaseGeneration(db) });
    } else {
      index = publicationsOf(db);
    }
    projectId = insertProject('publication-project');
    otherProjectId = insertProject('other-project');
    assetId = insertAsset(projectId, 'art.png');
  });

  afterEach(async () => {
    await worker?.close();
    worker = undefined;
    if (db) closeDatabase(db);
    db = undefined;
    if (tmpDir) fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  function insertProject(slug) {
    return Number(db.prepare("INSERT INTO projects (title, slug, status, project_type) VALUES (?, ?, 'tbd', 'images')").run(slug, slug).lastInsertRowid);
  }

  function insertAsset(ownerId, relativePath) {
    return Number(db.prepare(`
      INSERT INTO assets (project_id, relative_path, filename) VALUES (?, ?, ?)
    `).run(ownerId, relativePath, relativePath).lastInsertRowid);
  }

  function publication(overrides = {}, derivativeOverrides = {}) {
    const revision = overrides.revision ?? REVISION_A;
    return {
      projectId,
      assetId,
      directoryName: `r-${revision}-a1b2c3d4`,
      revision,
      generatedAt: '2026-09-26T10:00:00.000Z',
      cacheSchemaVersion: 1,
      derivativeConfigVersion: 1,
      sourceRelativePath: 'art.png',
      sourceSizeBytes: 4096,
      sourceMtime: '2026-09-25T10:00:00.000Z',
      sourceGeneration: 0,
      sourceInputFingerprint: null,
      policyFingerprint: 'aaaaaaaaaaaaaaaa',
      animated: false,
      frameCount: 1,
      sourcePreviewQuality: null,
      generationIdentityVersion: 1,
      derivatives: {
        thumbnail: {
          format: 'webp', width: 320, height: 240, sizeBytes: 1000, generationIdentity: '1111111111111111',
          ...derivativeOverrides.thumbnail,
        },
        preview: {
          format: 'png', width: 1600, height: 1200, sizeBytes: 90000, generationIdentity: '2222222222222222',
          ...derivativeOverrides.preview,
        },
      },
      ...overrides,
    };
  }

  function intentFor(input, overrides = {}) {
    return {
      projectId: input.projectId,
      assetId: input.assetId,
      candidateDirectoryName: input.directoryName,
      stagingDirectoryName: 'tmp-abcdef012345',
      expectedRevision: input.revision,
      previousDirectoryName: null,
      ...overrides,
    };
  }

  async function commit(input) {
    const intent = await index.acquireIntent(intentFor(input));
    expect(await index.finalizePublication(intent.intentId, input)).toBe(true);
    return intent;
  }

  function counts() {
    return {
      publications: db.prepare('SELECT COUNT(*) FROM generated_image_publications').pluck().get(),
      derivatives: db.prepare('SELECT COUNT(*) FROM generated_image_derivatives').pluck().get(),
      intents: db.prepare('SELECT COUNT(*) FROM generated_image_publication_intents').pluck().get(),
    };
  }

  describe('committed snapshot', () => {
    it('round-trips a complete thumbnail and preview snapshot', async () => {
      const input = publication();
      await commit(input);

      expect(await index.findPublication(projectId, assetId)).toEqual(input);
      expect(await index.findPublication(otherProjectId, assetId)).toBeNull();
      expect(counts()).toEqual({ publications: 1, derivatives: 2, intents: 0 });
    });

    it('keeps absent legacy metadata null instead of inventing defaults', async () => {
      const input = publication({
        policyFingerprint: undefined,
        animated: undefined,
        frameCount: undefined,
        sourcePreviewQuality: undefined,
        generationIdentityVersion: undefined,
      }, {
        thumbnail: { generationIdentity: undefined },
        preview: { format: 'webp', generationIdentity: undefined },
      });
      await commit(input);

      const snapshot = await index.findPublication(projectId, assetId);
      expect(snapshot).toMatchObject({
        policyFingerprint: null,
        animated: null,
        frameCount: null,
        sourcePreviewQuality: null,
        generationIdentityVersion: null,
      });
      expect(snapshot.derivatives.thumbnail.generationIdentity).toBeNull();
      expect(snapshot.derivatives.preview.generationIdentity).toBeNull();
      expect(db.prepare('SELECT animated FROM generated_image_publications').pluck().get()).toBeNull();
    });

    it('never returns a parent without its complete derivative pair', async () => {
      await commit(publication());
      db.prepare("DELETE FROM generated_image_derivatives WHERE kind = 'preview'").run();

      expect(await index.findPublication(projectId, assetId)).toBeNull();
    });

    it('rejects malformed or incomplete snapshots before any write', async () => {
      const input = publication();
      const intent = await index.acquireIntent(intentFor(input));
      const rejected = [
        { ...input, derivatives: { thumbnail: input.derivatives.thumbnail } },
        { ...input, derivatives: { ...input.derivatives, original: input.derivatives.preview } },
        publication({}, { preview: { format: 'jpeg' } }),
        publication({}, { thumbnail: { width: 0 } }),
        publication({}, { thumbnail: { height: 1.5 } }),
        publication({}, { preview: { sizeBytes: -1 } }),
        publication({}, { preview: { generationIdentity: null } }),
        publication({ sourceGeneration: -1 }),
        publication({ sourceSizeBytes: -1 }),
        publication({ sourceRelativePath: '' }),
        publication({ directoryName: '../r-0123456789abcdef-a1b2c3d4' }),
        publication({ directoryName: `r-${REVISION_B}-a1b2c3d4` }),
        publication({ revision: 'not-a-revision' }),
        publication({ animated: 1 }),
        publication({ sourcePreviewQuality: 'full' }),
      ];
      for (const candidate of rejected) {
        await expect(index.finalizePublication(intent.intentId, candidate)).rejects.toThrow(InvalidGeneratedImagePublicationError);
      }
      expect(counts()).toEqual({ publications: 0, derivatives: 0, intents: 1 });
    });

    it('cascades committed rows and intents when the asset is deleted', async () => {
      await commit(publication());
      await index.acquireIntent(intentFor(publication({ revision: REVISION_B })));

      db.prepare('DELETE FROM assets WHERE id = ?').run(assetId);

      expect(counts()).toEqual({ publications: 0, derivatives: 0, intents: 0 });
    });
  });

  describe('publication intents', () => {
    it('allows one unresolved intent per asset and never overwrites it', async () => {
      const first = await index.acquireIntent(intentFor(publication(), {
        previousDirectoryName: `r-${REVISION_B}-00aa11bb`,
      }));
      expect(first).toMatchObject({
        projectId,
        assetId,
        candidateDirectoryName: `r-${REVISION_A}-a1b2c3d4`,
        stagingDirectoryName: 'tmp-abcdef012345',
        expectedRevision: REVISION_A,
        previousDirectoryName: `r-${REVISION_B}-00aa11bb`,
      });
      expect(first.intentId).toEqual(expect.any(String));
      expect(first.createdAt).toEqual(expect.any(String));

      const competing = await index.acquireIntent(intentFor(publication({ revision: REVISION_B })));
      expect(competing).toBeNull();
      expect(await index.findIntent(projectId, assetId)).toEqual(first);
      expect(await index.listIntents()).toEqual([first]);
    });

    it('rejects an intent for an asset outside the named project', async () => {
      await expect(index.acquireIntent(intentFor(publication({ projectId: otherProjectId })))).rejects.toMatchObject({ reason: 'gone' });
      expect(await index.listIntents()).toEqual([]);
    });

    it('rejects invalid directory identities', async () => {
      const input = publication();
      for (const overrides of [
        { stagingDirectoryName: 'tmp-../x' },
        { candidateDirectoryName: `r-${REVISION_B}-a1b2c3d4` },
        { previousDirectoryName: input.directoryName },
        { previousDirectoryName: 'r-bad' },
      ]) {
        await expect(index.acquireIntent(intentFor(input, overrides))).rejects.toThrow(InvalidGeneratedImagePublicationError);
      }
    });

    it('lists every unresolved intent for targeted recovery', async () => {
      const secondAssetId = insertAsset(projectId, 'second.png');
      const first = await index.acquireIntent(intentFor(publication()));
      const second = await index.acquireIntent(intentFor(publication({ assetId: secondAssetId })));

      expect(await index.listIntents()).toEqual([first, second]);
    });

    it('clears an intent only for its owning intent ID', async () => {
      const intent = await index.acquireIntent(intentFor(publication()));

      expect(await index.clearIntent(projectId, assetId, 'stale-intent')).toBe(false);
      expect(await index.clearIntent(otherProjectId, assetId, intent.intentId)).toBe(false);
      expect(await index.findIntent(projectId, assetId)).toEqual(intent);

      expect(await index.clearIntent(projectId, assetId, intent.intentId)).toBe(true);
      expect(await index.findIntent(projectId, assetId)).toBeNull();

      const newer = await index.acquireIntent(intentFor(publication()));
      expect(await index.clearIntent(projectId, assetId, intent.intentId)).toBe(false);
      expect(await index.findIntent(projectId, assetId)).toEqual(newer);
    });
  });

  describe('atomic finalization', () => {
    it('replaces the complete snapshot and resolves the matching intent', async () => {
      await commit(publication());
      const replacement = publication({ revision: REVISION_B, sourceGeneration: 2, animated: true, frameCount: 4 }, {
        thumbnail: { format: 'png', width: 200, height: 100, sizeBytes: 50, generationIdentity: '3333333333333333' },
        preview: { format: 'webp', width: 800, height: 400, sizeBytes: 500, generationIdentity: '4444444444444444' },
      });
      const intent = await index.acquireIntent(intentFor(replacement, {
        previousDirectoryName: `r-${REVISION_A}-a1b2c3d4`,
      }));

      expect(await index.finalizePublication(intent.intentId, replacement)).toBe(true);

      expect(await index.findPublication(projectId, assetId)).toEqual(replacement);
      expect(await index.findIntent(projectId, assetId)).toBeNull();
      expect(counts()).toEqual({ publications: 1, derivatives: 2, intents: 0 });
    });

    it('keeps directory identity distinct when the revision token is unchanged', async () => {
      const original = publication();
      await commit(original);
      const regenerated = publication({ directoryName: `r-${REVISION_A}-99887766` });
      const intent = await index.acquireIntent(intentFor(regenerated, {
        previousDirectoryName: original.directoryName,
      }));

      expect(await index.finalizePublication(intent.intentId, regenerated)).toBe(true);

      const snapshot = await index.findPublication(projectId, assetId);
      expect(snapshot.revision).toBe(REVISION_A);
      expect(snapshot.directoryName).toBe(`r-${REVISION_A}-99887766`);
    });

    it('does nothing for a stale or unknown intent ID', async () => {
      const original = publication();
      await commit(original);
      const replacement = publication({ revision: REVISION_B });
      const intent = await index.acquireIntent(intentFor(replacement));

      expect(await index.finalizePublication('stale-intent', replacement)).toBe(false);
      expect(await index.finalizePublication(intent.intentId, { ...replacement, projectId: otherProjectId }))
        .toBe(false);

      expect(await index.findPublication(projectId, assetId)).toEqual(original);
      expect(await index.findIntent(projectId, assetId)).toEqual(intent);
    });

    it('refuses a publication other than the candidate its intent recorded', async () => {
      const original = publication();
      await commit(original);
      const intent = await index.acquireIntent(intentFor(publication({ revision: REVISION_B })));

      await expect(index.finalizePublication(
        intent.intentId,
        publication({ revision: REVISION_B, directoryName: `r-${REVISION_B}-deadbeef` }),
      )).rejects.toThrow(InvalidGeneratedImagePublicationError);

      expect(await index.findPublication(projectId, assetId)).toEqual(original);
      expect(await index.findIntent(projectId, assetId)).toEqual(intent);
    });

    it.each([
      ['a derivative insert', `CREATE TRIGGER inject_failure
        BEFORE INSERT ON generated_image_derivatives WHEN NEW.kind = 'preview'
        BEGIN SELECT RAISE(ABORT, 'injected failure'); END`],
      ['intent removal', `CREATE TRIGGER inject_failure
        BEFORE DELETE ON generated_image_publication_intents
        BEGIN SELECT RAISE(ABORT, 'injected failure'); END`],
    ])('rolls back completely when %s fails', async (_label, trigger) => {
      const original = publication();
      await commit(original);
      const replacement = publication({ revision: REVISION_B, sourceGeneration: 1 }, {
        thumbnail: { width: 10 },
      });
      const intent = await index.acquireIntent(intentFor(replacement));
      db.exec(trigger);

      await expect(index.finalizePublication(intent.intentId, replacement)).rejects.toThrow('injected failure');
      db.exec('DROP TRIGGER inject_failure');

      expect(await index.findPublication(projectId, assetId)).toEqual(original);
      expect(await index.findIntent(projectId, assetId)).toEqual(intent);
      expect(counts()).toEqual({ publications: 1, derivatives: 2, intents: 1 });
    });
  });

  it('keeps serving the committed snapshot while a candidate intent is pending', async () => {
    const original = publication();
    await commit(original);

    await index.acquireIntent(intentFor(publication({ revision: REVISION_B }), {
      previousDirectoryName: original.directoryName,
    }));

    expect(await index.findPublication(projectId, assetId)).toEqual(original);
  });

  /** Images of `projectId` that have previews, by their paths. */
  function images(...paths) {
    db.prepare("UPDATE projects SET project_dir = 'p' WHERE id = ?").run(projectId);
    return paths.map((relativePath) => {
      const id = insertAsset(projectId, relativePath);
      db.prepare("UPDATE assets SET extension = 'png', mime_type = 'image/png', size_bytes = 1, modified_at = 'x' WHERE id = ?").run(id);
      return id;
    });
  }
  const lifecycle = () => lifecycleRecords(db).get();
  const rebuild = () => rebuildRecords(db).get();
  const without = ({ updatedAt, ...record }) => record;

  describe('the import of an older cache', () => {
    it('gives a publication only to an asset that has none and no intent, and goes on to it', async () => {
      const [published, waiting, gone, fresh, last] = images('b.png', 'c.png', 'd.png', 'e.png', 'f.png');
      expect(await index.isIndexComplete()).toBe(false);
      expect(await index.readLifecycle()).toBeNull();
      expect(await index.importAsset(published, 'imported', publication({ assetId: published }))).toBeNull();
      const begun = await index.initializeLifecycle();
      expect(without(begun)).toEqual({ ...regenerationRecord('upgrade'), phase: 'running', repairRequired: false, upperBound: last });
      expect(begun.updatedAt).toMatch(/^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z$/);
      expect(await index.initializeLifecycle()).toEqual(begun);
      expect(await index.importPage(begun.cursor, begun.upperBound)).toEqual([published, waiting, gone, fresh, last].map((id) => ({ id, project_id: projectId })));
      expect(await index.importPage(gone, fresh)).toEqual([{ id: fresh, project_id: projectId }]);

      const first = publication({ assetId: published });
      await commit(first);
      await index.acquireIntent(intentFor(publication({ assetId: waiting })));
      const moment = index.moment();
      for (const id of [published, waiting]) {
        await index.importAsset(id, 'imported', publication({ assetId: id, directoryName: `r-${REVISION_A}-99887766` }));
      }
      db.prepare('DELETE FROM assets WHERE id = ?').run(gone);
      await index.importAsset(gone, 'imported', publication({ assetId: gone }));
      const imported = publication({ assetId: fresh });
      expect(index.unchangedSince(moment, { assetId: fresh, directoryName: null })).toBe(true);
      const record = await index.importAsset(fresh, 'imported', imported);
      expect(index.unchangedSince(moment, { assetId: fresh, directoryName: null })).toBe(false);
      expect(record).toEqual(lifecycle());
      expect(record).toMatchObject({ phase: 'running', cursor: fresh, repairRequired: false, counts: { alreadyPublished: 1, recoveryPending: 1, gone: 1, imported: 1 } });
      expect(await index.findPublication(projectId, published)).toEqual(first);
      expect(await index.findPublication(projectId, fresh)).toEqual(imported);
      expect(await index.importAsset(fresh, 'missing')).toBeNull();
      expect(await index.importAsset(last + 1, 'missing')).toBeNull();
      expect(await index.isIndexComplete()).toBe(false);
      expect(await index.importAsset(last, 'malformed')).toMatchObject({ phase: 'completed', cursor: last, repairRequired: true });
      expect(await index.isIndexComplete()).toBe(true);
      expect(await index.importAsset(last, 'missing')).toBeNull();
    });

    it('records every outcome, and which of them need a repair', async () => {
      for (const outcome of BACKFILL_OUTCOMES.slice(1)) {
        db.exec("DELETE FROM assets; DELETE FROM app_meta WHERE key LIKE 'images.%'");
        const [id] = images(`${outcome}.png`);
        await index.initializeLifecycle();
        const repairRequired = !['alreadyPublished', 'recoveryPending', 'gone'].includes(outcome);
        expect(await index.importAsset(id, outcome)).toMatchObject({ phase: 'completed', repairRequired, counts: { [outcome]: 1 } });
      }
      await expect(index.importAsset(1, 'fine')).rejects.toMatchObject({ reason: 'failed' });
    });

    it('ends when no asset is left to it, and not before', async () => {
      const [id] = images('b.png');
      const begun = await index.initializeLifecycle();
      expect(await index.completeImport()).toEqual(begun);
      db.prepare('DELETE FROM assets WHERE id = ?').run(id);
      expect(await index.completeImport()).toMatchObject({ phase: 'completed', cursor: id });
    });

    it('takes no import on the word of a record that is none', async () => {
      images('b.png');
      for (const broken of ['', 'x', '{"version":1,"mode":"upgrade"}', JSON.stringify({ ...regenerationRecord('restore'), phase: 'running' })]) {
        db.prepare('INSERT OR REPLACE INTO app_meta (key, value) VALUES (?, ?)').run(GENERATED_IMAGE_PUBLICATION_LIFECYCLE_KEY, broken);
        await expect(index.readLifecycle()).rejects.toMatchObject({ reason: 'invalid' });
        await expect(index.requireRepair()).rejects.toMatchObject({ reason: 'failed' });
        expect(without(await index.initializeLifecycle())).toEqual(regenerationRecord('reset'));
      }
    });
  });

  it('gives up a candidate with the repair that needs, and only its own', async () => {
    images('b.png');
    await index.initializeLifecycle();
    const { intentId } = await index.acquireIntent(intentFor(publication()));
    expect(await index.abandonIntent(projectId, assetId, 'another')).toBe(false);
    expect(await index.abandonIntent(otherProjectId, assetId, intentId)).toBe(false);
    expect([counts().intents, lifecycle().repairRequired]).toEqual([1, false]);
    expect(await index.abandonIntent(projectId, assetId, intentId)).toBe(true);
    expect([counts().intents, lifecycle().repairRequired]).toEqual([0, true]);
    expect(await index.abandonIntent(projectId, assetId, intentId)).toBe(false);
  });

  describe('the rebuild', () => {
    const START = { attempted: 0, succeeded: 0, failed: 0, skipped: 0, failures: [] };

    it('answers a repair need with the run that visits everything, or keeps it', async () => {
      const [first, second] = images('b.png', 'c.png');
      expect(await index.admitRepair()).toBeNull();
      lifecycleRecords(db).save(regenerationRecord('restore'));
      expect(await index.admitRepair()).toBe('queued');
      expect(lifecycle().repairRequired).toBe(false);
      const { record, policyCurrent } = await index.readRebuild();
      expect(record).toEqual({
        version: 1, runId: expect.stringMatching(/^[0-9a-f-]{36}$/), mode: 'automatic', phase: 'queued', previousPolicy: imagePolicyOf(db),
        targetPolicy: imagePolicyOf(db), reconcileAll: true, cursor: 0, upperBound: second, total: 2, ...START, reason: 'publication-repair',
      });
      expect(policyCurrent).toBe(true);
      expect(record).toEqual(rebuild());
      // The worker compares the two as text.
      expect(JSON.stringify(record.targetPolicy)).toBe(JSON.stringify(imagePolicyOf(db)));
      const again = async () => { await index.requireRepair(); return [await index.admitRepair(), lifecycle().repairRequired]; };
      expect(await again()).toEqual(['covered', false]);
      expect(await index.claimRebuild(record.runId)).toBe(true);
      expect(await again()).toEqual(['queued', false]);
      rebuildQueue(rebuildRecords(db)).queueManual(imagePolicyOf(db));
      expect(await again()).toEqual(['covered', false]);
      expect(await index.claimRebuild(rebuild().runId)).toBe(true);
      expect(await again()).toEqual(['deferred', true]);
      expect(await index.finishRebuild(rebuild().runId)).toBe(true);
      expect(await again()).toEqual(['queued', false]);
      expect((await index.rebuildPage(0, second)).map(({ id }) => id)).toEqual([first, second]);
      expect(await index.rebuildPage(first, second)).toEqual([{
        id: second, project_id: projectId, extension: 'png', source_animated: null, is_present: 1, relative_path: 'c.png', size_bytes: 1, modified_at: 'x',
      }]);
      expect(await index.rebuildPage(second, second)).toEqual([]);
    });

    it('goes from its claim to its end, and a run that was replaced writes nothing more', async () => {
      const [first, second] = images('b.png', 'c.png');
      const queue = rebuildQueue(rebuildRecords(db));
      queue.queueManual(imagePolicyOf(db));
      const { runId } = rebuild();
      const standing = { runId, cursor: first, attempted: 1, succeeded: 0, failed: 1, skipped: 0, failures: [{ assetId: first, message: 'no “source”' }] };
      expect(await index.checkpointRebuild(standing)).toBe(false);
      expect(await index.claimRebuild(runId)).toBe(true);
      expect(await index.claimRebuild(runId)).toBe(false);
      expect(rebuild()).toMatchObject({ phase: 'running', started: true });
      expect(await index.checkpointRebuild(standing)).toBe(true);
      expect(await index.checkpointRebuild(standing)).toBe(true);
      expect(rebuild()).toMatchObject(standing);
      await expect(index.checkpointRebuild({ ...standing, cursor: 0 })).rejects.toMatchObject({ reason: 'failed' });
      await expect(index.checkpointRebuild({ ...standing, cursor: second + 1 })).rejects.toMatchObject({ reason: 'failed' });
      expect(await index.checkpointRebuild({ ...standing, cursor: second, skipped: 1 })).toBe(true);
      // A policy that is no longer in effect ends it before anything replaces it.
      const before = imagePolicyOf(db);
      setImagePolicy(db, { ...before, preview: { ...before.preview, maxDimension: 800 } });
      expect((await index.readRebuild()).policyCurrent).toBe(false);
      expect(await index.finishRebuild(runId)).toBe(false);
      setImagePolicy(db, before);
      expect(await index.finishRebuild(runId)).toBe(true);
      expect(rebuild().phase).toBe('completed_with_failures');
      expect(await index.failRebuild(runId, 'late')).toBe(false);

      queue.queueManual(before);
      const replaced = rebuild().runId;
      await index.claimRebuild(replaced);
      queue.queueManual(before);
      const kept = rebuild();
      expect([await index.checkpointRebuild({ runId: replaced, cursor: first, ...START }), await index.finishRebuild(replaced), await index.failRebuild(replaced, 'x')])
        .toEqual([false, false, false]);
      expect(rebuild()).toEqual(kept);
      expect(await index.failRebuild(kept.runId, 'why')).toBe(true);
      expect(rebuild()).toEqual({ ...kept, phase: 'failed', runnerError: 'why' });
    });

    it('is taken up at a start as it was left', async () => {
      const [first, second] = images('b.png', 'c.png');
      await index.recoverRebuild();
      expect(rebuild()).toBeNull();
      const policy = imagePolicyOf(db);
      const left = { ...START, version: 1, runId: 'left', mode: 'automatic', phase: 'running', previousPolicy: null, targetPolicy: policy, reconcileAll: false,
        cursor: first, upperBound: first, total: 9, attempted: 1, succeeded: 1, started: true };
      const taken = async (record, options) => {
        rebuildRecords(db).save(record);
        await index.recoverRebuild(options);
        return rebuild();
      };
      expect(await taken(left)).toEqual({ ...left, ...START, phase: 'queued', cursor: 0, upperBound: second, total: 2 });
      expect(await taken(left, { restartAutomatic: false })).toEqual({ ...left, phase: 'queued' });
      expect(await taken({ ...left, mode: 'manual' })).toEqual({ ...left, mode: 'manual', phase: 'queued' });
      expect(await taken({ ...left, phase: 'failed', runnerError: 'why' })).toEqual({ ...left, phase: 'queued' });
      expect(await taken({ ...left, phase: 'completed' })).toEqual({ ...left, phase: 'completed' });
      const fresh = { ...START, version: 1, runId: expect.not.stringMatching('left'), mode: 'automatic', phase: 'queued', previousPolicy: null, targetPolicy: policy,
        reconcileAll: true, cursor: 0, upperBound: second, total: 2 };
      const other = { ...policy, thumbnail: { ...policy.thumbnail, webpQuality: 11 } };
      expect(await taken({ ...left, targetPolicy: other })).toEqual({ ...fresh, previousPolicy: other });
      for (const broken of ['', '{', '{"version":9}', JSON.stringify({ ...left, cursor: second + 1 }), JSON.stringify({ ...left, targetPolicy: null })]) {
        db.prepare('INSERT OR REPLACE INTO app_meta (key, value) VALUES (?, ?)').run(GENERATED_IMAGE_REBUILD_KEY, broken);
        await expect(index.readRebuild()).rejects.toMatchObject({ reason: 'invalid' });
        await expect(index.claimRebuild('left')).rejects.toMatchObject({ reason: 'failed' });
        await index.recoverRebuild();
        expect(rebuild()).toEqual(fresh);
      }
    });
  });

  it('lists more intents than one page tells, each once and oldest first', async () => {
    const ids = [];
    db.transaction(() => {
      for (let n = 0; n < 70; n += 1) {
        const id = insertAsset(projectId, `many/${n}.png`);
        ids.unshift(id);
        db.prepare(`INSERT INTO generated_image_publication_intents
          (asset_id, project_id, intent_id, candidate_directory_name, staging_directory_name, expected_revision, created_at)
          VALUES (?, ?, ?, ?, 'tmp-abcdef', ?, ?)`).run(id, projectId, `i${n}`, `r-${REVISION_A}-a1b2c3d4`, REVISION_A, `2026-01-01 00:00:${99 - n}`);
      }
    })();
    expect((await index.listIntents()).map((intent) => intent.assetId)).toEqual(ids);
  });

  function protect(held, { source = null, project = projectId } = {}) {
    db.exec('DELETE FROM native_operation_items; DELETE FROM native_operations');
    db.prepare(`INSERT INTO native_operations (operation_id, generation, label, project_id, root_label, private_dir, phase, created_at, updated_at)
      VALUES (?, ?, 'Fixture', ?, 'projects', 'd', 'executing', 1, 1)`).run('1'.repeat(32), 'f'.repeat(32), project);
    db.prepare(`INSERT INTO native_operation_items (operation_id, ordinal, effect, path, source_path, state, pending)
      VALUES (?, 0, 'move', ?, ?, 'planned', 1)`).run('1'.repeat(32), held, source);
  }

  it.each([['the file', 'Art/Σ/b.png', null], ['its name in another case', 'ART/σ/B.PNG', null], ['a folder above it', 'art', null],
    ['something beneath it', 'Art/Σ/b.png/part', null], ['the source of a move', 'elsewhere', 'aRt/Σ']])(
    'refuses every step to a publication while %s is protected, and no other asset\'s', async (_label, held, source) => {
      const other = publication({ assetId: insertAsset(projectId, 'art2/b.png'), sourceRelativePath: 'art2/b.png' });
      const input = publication({ assetId: insertAsset(projectId, 'Art/Σ/b.png'), sourceRelativePath: 'Art/Σ/b.png' });
      const pending = { reason: 'protected', code: 'NATIVE_PATH_PENDING' };
      protect(held, { source });
      expect(await index.isSourceProtected(projectId, input.assetId)).toBe(true);
      await expect(index.acquireIntent(intentFor(input))).rejects.toMatchObject(pending);
      db.prepare("UPDATE assets SET extension = 'png', mime_type = 'image/png' WHERE id = ?").run(input.assetId);
      await index.initializeLifecycle();
      // Not imported, and made again instead.
      expect(await index.importAsset(input.assetId, 'imported', input)).toMatchObject({ repairRequired: true, counts: { imported: 0, stale: 1 } });
      lifecycleRecords(db).setRepairRequired(false);
      expect(counts()).toEqual({ publications: 0, derivatives: 0, intents: 0 });
      expect(await index.isSourceProtected(projectId, other.assetId)).toBe(false);
      await commit(other);

      db.exec('UPDATE native_operation_items SET pending = 0');
      const intent = await index.acquireIntent(intentFor(input));
      protect(held, { source });
      await expect(index.finalizePublication(intent.intentId, input)).rejects.toMatchObject(pending);
      await expect(index.abandonIntent(projectId, input.assetId, intent.intentId, { unlessProtected: 'Art/Σ/b.png' })).rejects.toMatchObject(pending);
      expect(await index.abandonIntent(projectId, input.assetId, 'another', { unlessProtected: 'Art/Σ/b.png' })).toBe(false);
      expect(await index.findIntent(projectId, input.assetId)).toEqual(intent);
      expect(lifecycle().repairRequired).toBe(false);
      protect(held, { source, project: otherProjectId });
      expect(await index.finalizePublication(intent.intentId, input)).toBe(true);
    },
  );

  it('refuses every operation once the database is another one', async () => {
    db.prepare("UPDATE app_meta SET value = ? WHERE key = 'creation_operation_generation'").run('0'.repeat(32));
    const replaced = /\((stale|failed|unavailable)/;
    await expect(index.findPublication(projectId, assetId)).rejects.toThrow(replaced);
    await expect(index.acquireIntent(intentFor(publication()))).rejects.toThrow(replaced);
    for (const operation of [
      () => index.readLifecycle(), () => index.isIndexComplete(), () => index.importPage(0, 1), () => index.readRebuild(), () => index.rebuildPage(0, 1),
      () => index.initializeLifecycle(), () => index.importAsset(assetId, 'missing'), () => index.completeImport(), () => index.requireRepair(),
      () => index.admitRepair(), () => index.recoverRebuild(), () => index.claimRebuild('x'), () => index.finishRebuild('x'),
    ]) await expect(operation(), String(operation)).rejects.toThrow(replaced);
    expect([lifecycle(), rebuild()]).toEqual([null, null]);
    expect(counts()).toEqual({ publications: 0, derivatives: 0, intents: 0 });
  });

  it('tells at once whether this process published an asset since a moment', async () => {
    const first = publication();
    await commit(first);
    const moment = index.moment();
    const read = await index.findPublication(projectId, assetId);
    expect(index.unchangedSince(moment, read)).toBe(true);
    await commit(publication({ assetId: insertAsset(projectId, 'second.png') }));
    expect(index.unchangedSince(moment, read)).toBe(true);
    const next = publication({ directoryName: `r-${REVISION_A}-99887766` });
    await commit(next);
    expect(index.unchangedSince(moment, read)).toBe(false);
    expect(index.unchangedSince(moment, next)).toBe(true);
    expect(index.unchangedSince(index.moment(), next)).toBe(true);
  });

  it('serves many pages of thumbnails at once without refusing any', async () => {
    await commit(publication());
    const found = await Promise.all(Array.from({ length: 300 }, () => index.findPublication(projectId, assetId)));
    expect(found.every((one) => one?.assetId === assetId)).toBe(true);
  });

  it.runIf(core)('is refused by Core for any authority and for any member it does not name', async () => {
    const channel = nativeJobChannel(worker);
    const generation = databaseGeneration(db);
    for (const member of ['authority', 'authority_owner', 'sql', 'table', 'key', 'record']) {
      for (const operation of ['intents', 'lifecycle', 'rebuild']) {
        await expect(channel.read(PUBLICATION_READ, { operation, generation, [member]: '1' })).rejects.toMatchObject({ code: 'malformed_message' });
      }
      for (const operation of ['initialize_lifecycle', 'admit_repair', 'require_repair', 'complete_import']) {
        await expect(channel.changePublication({ operation, generation, [member]: '1' })).rejects.toMatchObject({ code: 'malformed_message' });
      }
      await expect(channel.changePublication({
        operation: 'clear_intent', generation, project_id: projectId, asset_id: assetId, intent_id: 'x', [member]: '1',
      })).rejects.toMatchObject({ code: 'malformed_message' });
    }
    await expect(channel.read(PUBLICATION_READ, { operation: 'intents', generation: '0'.repeat(32) })).rejects.toMatchObject({ code: 'generation_changed' });
    await expect(channel.changePublication({
      operation: 'clear_intent', generation: '0'.repeat(32), project_id: projectId, asset_id: assetId, intent_id: 'x',
    })).rejects.toMatchObject({ code: 'generation_changed' });
  });
});

describe('the client of the index of generated images', () => {
  const generation = '1'.repeat(32);
  const client = (channel) => createGeneratedImagePublicationClient({ generation, channel: () => channel });

  it('needs a connection and a generation', () => {
    expect(() => createGeneratedImagePublicationClient({ generation })).toThrow(TypeError);
    expect(() => createGeneratedImagePublicationClient({ connection: {} })).toThrow(TypeError);
  });

  it('names its generation and its operation, and no authority', async () => {
    const channel = { read: vi.fn(async () => ({ intent: null })), changePublication: vi.fn(async () => ({ outcome: 'committed', applied: { cleared: true } })) };
    await client(channel).findIntent(1, 2);
    await client(channel).clearIntent(1, 2, 'x');
    expect(channel.read.mock.calls[0].slice(0, 2)).toEqual([PUBLICATION_READ, { operation: 'intent', generation, project_id: 1, asset_id: 2 }]);
    expect(channel.changePublication.mock.calls[0]).toEqual([{ operation: 'clear_intent', generation, project_id: 1, asset_id: 2, intent_id: 'x' }]);
  });

  it.each([
    [{ outcome: 'uncertain', failure: 'lost' }, 'uncertain'], [{ outcome: 'failed', failure: 'no' }, 'failed'], [null, 'uncertain'],
    [{ outcome: 'refused', refusal: 'generation_changed' }, 'stale'], [{ outcome: 'refused', refusal: 'else' }, 'failed'],
  ])('tells %j as %s, and asks once', async (told, reason) => {
    const channel = { changePublication: vi.fn(async () => told) };
    await expect(client(channel).clearIntent(1, 2, 'x')).rejects.toMatchObject({ reason });
    expect(channel.changePublication).toHaveBeenCalledTimes(1);
  });

  it('takes no publication for unchanged after a finalization whose end is not known', async () => {
    const index = client({ changePublication: async () => ({ outcome: 'uncertain' }) });
    const snapshot = {
      projectId: 1, assetId: 2, directoryName: `r-${REVISION_A}-a1b2c3d4`, revision: REVISION_A, generatedAt: 'x', cacheSchemaVersion: 1,
      derivativeConfigVersion: 1, sourceRelativePath: 'a', sourceSizeBytes: 1, sourceMtime: 'x', sourceGeneration: 0,
      derivatives: { thumbnail: { format: 'webp', width: 1, height: 1, sizeBytes: 1 }, preview: { format: 'webp', width: 1, height: 1, sizeBytes: 1 } },
    };
    const moment = index.moment();
    await expect(index.finalizePublication('x', snapshot)).rejects.toMatchObject({ reason: 'uncertain' });
    expect(index.unchangedSince(moment, snapshot)).toBe(false);
  });

  it('has at most four reads under way, and every one of them answered', async () => {
    let now = 0;
    let most = 0;
    const index = client({ read: async () => {
      now += 1; most = Math.max(most, now);
      await new Promise((resolve) => { setTimeout(resolve, 2); });
      now -= 1;
      return { intent: null };
    } });
    expect(await Promise.all(Array.from({ length: 40 }, () => index.findIntent(1, 2)))).toHaveLength(40);
    expect(most).toBe(4);
  });

  it('is told as unavailable what the worker has no answer for', async () => {
    const index = client({ read: async () => { throw new WorkerErrorResponse({ code: 'read_unavailable', message: 'no', id: null }); } });
    await expect(index.findIntent(1, 2)).rejects.toMatchObject({ reason: 'unavailable' });
  });

  it('accepts from the worker only what answers the operation', () => {
    const answer = (operation, told) => () => readReadResult({ type: PUBLICATION_READ, ...told }, { type: PUBLICATION_READ, operation });
    expect(answer('protected', { protected: false })).not.toThrow();
    expect(answer('rebuild', { rebuild: '{}', policy_current: true })).not.toThrow();
    for (const [operation, told] of [['lifecycle', { lifecycle: {} }], ['lifecycle', { lifecycle: 'x' }], ['rebuild', { rebuild: null }],
      ['rebuild', { rebuild: null, policy_current: null }], ['import_page', { images: [{ id: 1 }] }], ['rebuild_page', { images: null }], ['protected', { protected: 1 }], ['protected', { intent: null }], ['intents', { intents: [], more: true }],
      ['intent', { intent: {} }], ['publication', { publication: null, path: '/x' }], ['publication', { publication: [] }]]) {
      expect(answer(operation, told), operation).toThrow();
    }
    expect(PUBLICATION_CHANGE).toBe('publication_change');
  });
});
