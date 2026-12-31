// The client of catalogue changes against a stand-in job channel: what it asks
// for, and what each end of a delivery establishes. What a change means is
// Core's, tested against the real worker (tests/tag-service.test.js,
// tests/project-option-catalogue-service.test.js, native/creatorcrate-native).
import { describe, expect, it } from 'vitest';
import {
  CatalogueChangeError, CatalogueChangeRefusal, createCatalogueChanges,
} from '../src/native/catalogue-changes.js';
import { WorkerErrorResponse } from '../src/native/worker-protocol.js';
import { effectiveTimeZone } from '../src/util/date.js';
import { catalogueChangesOf } from './helpers/catalogue-changes-core.js';
import { openTestDatabase } from './helpers/database.js';
import { catalogueRecords } from './helpers/catalogue-records.js';

// `end(delivery, summary)` ends the followed job; `admit` admits it.
function channel({ reserve = () => {}, admit = async () => 7, end = () => {}, summary = (specification) => ({ operation: specification.operation }) } = {}) {
  const seen = { specifications: [], creations: [], admitted: [], released: 0 };
  return {
    seen,
    reserve() { reserve(); return { release() { seen.released += 1; } }; },
    async admit(project, spec) { seen.admitted.push([project, spec]); return admit(); },
    async follow(delivery, { prepare, consume, projectId, projectOperationCoordinator }) {
      const { text, creation } = await prepare();
      const specification = JSON.parse(text);
      seen.specifications.push(specification);
      if (creation) seen.creations.push(creation);
      expect([projectId, projectOperationCoordinator]).toEqual([null, null]);
      delivery.authorized = true;
      end(delivery);
      return consume({ result: { catalogue_change: summary(specification) } });
    },
  };
}
const changesOver = (given) => createCatalogueChanges({ channel: () => given });
const caught = (promise) => promise.then(() => { throw new Error('it did not fail'); }, (error) => error);

describe('catalogue change delivery', () => {
  it('requires a connection or a channel', () => {
    expect(() => createCatalogueChanges()).toThrow(TypeError);
  });

  it('asks for each change as one job of no project, with well-formed text', async () => {
    const given = channel({ summary: ({ operation }) => ({ operation, outcome: 'committed', applied: { project: { id: 3 }, tag: { id: 1 }, changed: true, count: 2 } }) });
    const changes = changesOver(given);
    expect(await changes.archiveProject(3)).toEqual({ id: 3 });
    expect(await changes.ensureTag('NS\ud800FW')).toEqual({ tag: { id: 1 }, created: true });
    expect(await changes.renameTag(1, 'Name')).toMatchObject({ tag: { id: 1 }, changed: true });
    expect(await changes.deleteOption('status', 'old', 'new')).toBe(2);
    expect(await changes.selectPrimaryImage(3, 9)).toMatchObject({ changed: true });
    expect(await changes.clearPrimaryImage(3, 9)).toMatchObject({ changed: true });
    expect(await changes.removeMissingAssets(3)).toMatchObject({ count: 2 });
    expect(given.seen.specifications).toEqual([
      { operation: 'archive_project', project: 3, time_zone: effectiveTimeZone() }, { operation: 'ensure_tag', name: 'NS\ufffdFW' },
      { operation: 'rename_tag', tag: 1, name: 'Name' },
      { operation: 'delete_option', catalogue: 'status', value: 'old', replacement: 'new' },
      { operation: 'select_primary_image', project: 3, asset: 9 }, { operation: 'clear_primary_image', project: 3, asset: 9 },
      { operation: 'remove_missing_assets', project: 3 },
    ]);
    expect(given.seen.admitted.every(([project, spec]) => project === null && spec.kind === 'catalogue_change')).toBe(true);
    expect(given.seen.released).toBe(7);
  });

  it('names each part of a Book’s contents by what it is, and a title that is no text as none', async () => {
    const given = channel({ summary: ({ operation }) => ({ operation, outcome: 'committed', applied: { count: 2, changed: true } }) });
    const changes = changesOver(given);
    expect(await changes.reorderBookContents(3, [{ type: 'page', id: 5, page: {} }, { type: 'chapter', id: 5 }])).toEqual({ count: 2, changed: true });
    await changes.updateBook(3, 'A\ud800');
    await changes.updateBook(3, undefined);
    await changes.updateChapter(4, ['A']);
    await changes.reorderChapters(3, [4]);
    expect(given.seen.specifications).toEqual([
      { operation: 'reorder_contents', book: 3, items: [{ page: 5 }, { chapter: 5 }] },
      { operation: 'update_book', book: 3, title: 'A\ufffd' }, { operation: 'update_book', book: 3 },
      { operation: 'update_chapter', chapter: 4, title: null },
      { operation: 'reorder_chapters', book: 3, chapters: [4] },
    ]);
  });

  it('sends a document as its JSON text and no choice as none', async () => {
    const given = channel({ summary: ({ operation }) => ({ operation, outcome: 'committed', applied: { changed: true } }) });
    const changes = changesOver(given);
    await changes.replacePreset(4, { positive: [{ type: 'remove', text: '\ud800' }] });
    await changes.replacePreset(4, undefined);
    await changes.replaceScaleMap({ default: 0.10 });
    await changes.renamePreset(4, 'A\ud800');
    expect([await changes.chooseWatermark(2), await changes.chooseWatermark(null)]).toEqual([true, true]);
    expect(given.seen.specifications).toEqual([
      { operation: 'replace_preset', preset: 4, config: '{"positive":[{"type":"remove","text":"\\ud800"}]}' },
      { operation: 'replace_preset', preset: 4, config: 'null' },
      { operation: 'replace_scale_map', definition: '{"default":0.1}' },
      { operation: 'rename_preset', preset: 4, name: 'A\ufffd' },
      { operation: 'choose_watermark', watermark: 2 },
      { operation: 'choose_watermark' },
    ]);
  });

  it('asks for each change of a Page with only what is given, and an owner only with a deletion', async () => {
    const applied = { record: { id: 7 }, changed: true, count: 2 };
    const given = channel({ summary: ({ operation }) => ({ operation, outcome: 'committed', applied }) });
    const changes = changesOver(given);
    await changes.updatePage(7, { title: 'A\ud800', content: '# B', projectIds: [2, 1], assetIds: [] });
    await changes.updatePage(7, { content: '' });
    await changes.restorePageRevision(7, 3);
    await changes.movePage(7, { chapterId: 4 });
    await changes.reorderPages({ bookId: 5 }, [8, 7]);
    const order = [{ type: 'chapter', id: 4, pages: [7] }, { type: 'page', id: 8 }];
    expect(await changes.reorderBookHierarchy(5, order, [...order].reverse())).toBe(true);
    await changes.reorderRelatedNotes(2, [7, 8], [8, 7]);
    await changes.deletePage(7);
    await changes.deletePage(7, { deletionId: 'd', ownerKey: 'o' });
    await changes.undoPageDeletion({ deletionId: 'd', ownerKey: 'o', noteId: 7, expiresAt: 9 });
    const [chapter, page] = [[{ chapter: 4 }, { inner: 7 }], [{ page: 8 }]];
    expect(given.seen.specifications).toEqual([
      { operation: 'update_page', page: 7, title: 'A\ufffd', content: '# B', projects: [2, 1], assets: [] },
      { operation: 'update_page', page: 7, content: '' },
      { operation: 'restore_revision', page: 7, revision: 3 },
      { operation: 'move_page', page: 7, to: { chapter: 4 } },
      { operation: 'reorder_pages', of: { book: 5 }, pages: [8, 7] },
      { operation: 'reorder_hierarchy', book: 5, expected: [...chapter, ...page], target: [...page, ...chapter] },
      { operation: 'reorder_related', project: 2, expected: [7, 8], notes: [8, 7] },
      { operation: 'delete_page', page: 7 },
      { operation: 'delete_page', page: 7, deletion: 'd', owner_key: 'o' },
      { operation: 'undo_deletion', deletion: 'd', owner_key: 'o', page: 7, expires_at: 9 },
    ]);
  });

  it('gives a definitive refusal with its code and field messages', async () => {
    const error = await caught(changesOver(channel({
      summary: ({ operation }) => ({ operation, outcome: 'refused', refusal: 'TAG_NAME_TAKEN', fields: { name: 'Taken.' } }),
    })).renameTag(1, 'Name'));
    expect(error).toBeInstanceOf(CatalogueChangeRefusal);
    expect(error).toMatchObject({ operation: 'rename_tag', code: 'TAG_NAME_TAKEN', fields: { name: 'Taken.' } });
  });

  it.each([
    ['no owner is free', { reserve: () => { throw Object.assign(new Error('internal detail'), { code: 'native_busy' }); } }, { busy: true, status: 503 }],
    ['it is not admitted', { admit: async () => { throw new Error('internal detail'); } }, { busy: false, status: 503 }],
    ['it is not authorized', { end: (delivery) => { delivery.authorized = false; throw new Error('internal detail'); } }, { busy: false, status: 503 }],
    ['Core wrote nothing', { summary: ({ operation }) => ({ operation, outcome: 'failed', failure: 'internal detail' }) }, { busy: false, status: 500 }],
  ])('establishes that nothing was changed when %s', async (_name, given, expected) => {
    const error = await caught(changesOver(channel(given)).deleteTag(1));
    expect(error).toBeInstanceOf(CatalogueChangeError);
    expect(error).toMatchObject({ disposition: 'not_performed', ...expected });
    expect(error.message).toContain('Nothing was changed.');
    expect(error.message).not.toContain('internal detail');
  });

  it.each([
    ['its outcome is lost', { end: () => { throw new Error('internal detail'); } }],
    ['its retained outcome is missing', { summary: () => null }],
    ['another outcome is given', { summary: () => ({ operation: 'archive_project', outcome: 'committed' }) }],
    ['Core does not know', { summary: ({ operation }) => ({ operation, outcome: 'uncertain', failure: 'internal detail' }) }],
  ])('claims nothing about an authorized change when %s', async (_name, given) => {
    const error = await caught(changesOver(channel(given)).deleteTag(1));
    expect(error).toMatchObject({ name: 'CatalogueChangeError', disposition: 'uncertain', status: 500 });
    expect(error.message).toContain('could not be confirmed');
    expect(error.message).not.toMatch(/nothing was changed|internal detail/i);
  });

  it('gives the refusal of the request itself as it is', async () => {
    const refusal = new WorkerErrorResponse({ code: 'csrf_invalid', message: 'refused', id: null });
    const given = { admit: async () => { throw refusal; } };
    expect(await caught(changesOver(channel(given)).deleteTag(1))).toBe(refusal);
  });

  describe('a keyed creation', () => {
    const request = {
      claims: {
        operationId: 'ab'.repeat(16), generation: 'cd'.repeat(16), ownerKey: 'installation:v1', operationType: 'settings.tag.create',
        targetScope: 'tags', admissionDeadline: 5, capability: 'deliver',
      },
      fingerprint: { version: 1, digest: 'ef'.repeat(32) },
      intent: { name: 'Tag' },
      canonical: Buffer.from('["canonical"]'),
    };
    const create = (given) => changesOver(channel(given)).create(request, { ticket: 'v1.t' });

    it('is bound with its exact ticket and canonical payload', async () => {
      const given = channel({ summary: () => ({ operation: 'create', outcome: 'committed', keyed: { disposition: 'committed', replayed: false, state: 'committed', result: { id: 1 } }, fields: null }) });
      expect(await changesOver(given).create(request, { ticket: 'v1.t' })).toEqual({
        disposition: 'committed', replayed: false, state: 'committed', outcomeCode: null, fields: null, result: { id: 1 },
      });
      expect(given.seen.creations).toEqual([{
        ticket: 'v1.t', operationType: 'settings.tag.create', targetScope: 'tags',
        displayName: request.canonical.toString('base64'), directorySlug: '',
      }]);
    });

    it('tells a delivery without an answer by what it establishes', async () => {
      const busy = Object.assign(new Error('busy'), { code: 'native_busy' });
      expect(await create({ reserve: () => { throw busy; } })).toEqual({ disposition: 'busy' });
      expect(await create({ admit: async () => { throw new Error('lost'); } })).toEqual({ disposition: 'unavailable' });
      expect(await create({ end: () => { throw new Error('lost'); } })).toEqual({ disposition: 'outcome-unknown' });
      expect(await create({ summary: () => ({ operation: 'create', keyed: null }) })).toEqual({ disposition: 'outcome-unknown' });
    });
  });

  it('commits through the real worker and reads its own change back', async () => {
    const db = openTestDatabase();
    try {
      const { tag, created } = await catalogueChangesOf(db).ensureTag('NSFW');
      expect(created).toBe(true);
      expect(catalogueRecords(db).findById(tag.id)).toMatchObject({ display_name: 'NSFW', normalized_name: 'nsfw' });
    } finally {
      db.close();
    }
  });
});
