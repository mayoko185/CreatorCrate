// Archive, Watermark, Convert, Workflow Prompt and queued Rename as the
// application has CreatorCrate Core carry them out: its own routes and
// composition, the real worker and the real codec adapter
// (helpers/connected-processing.js). Archive and Watermark have suites of their
// own; here are the other three, what a page is told of every kind of end, and
// all five beside each other and beside the project's other work.
import { randomBytes } from 'node:crypto';
import { deflateSync } from 'node:zlib';
import request from 'supertest';
import sharp from 'sharp';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { databaseGeneration } from '../src/db.js';
import { createPngChunk, editWorkflowPromptsInPng, parsePngChunks, PNG_SIGNATURE } from '../src/services/workflow-prompt-editor.js';
import { WAIT, connectedProcessing, image } from './helpers/connected-processing.js';
import { requireRecovery } from './helpers/processing-recovery-evidence.js';
import { makeZip } from './helpers/zip-fixture.js';

let h;
beforeEach(async () => { h = await connectedProcessing(); });
afterEach(async () => { await h.close(); });

const FORMATS = ['png', 'jpg', 'jpeg', 'bmp', 'gif', 'webp'];
const convert = (format, originalHandling = 'keep') => ({ format, quality: 80, originalHandling });
const RULES = { positive: { rules: [{ type: 'append', text: ', ink 墨' }] }, negative: { rules: [] } };
const unchanged = { added: 0, removed: 0, updated: 0 };

const withChunk = (png, chunk) => {
  const end = png.length - 12;
  return Buffer.concat([png.subarray(0, end), chunk, png.subarray(end)]);
};
const latin = (text) => Buffer.from(text, 'latin1');
const prompted = {
  tEXt: (png, text) => withChunk(png, createPngChunk('tEXt', Buffer.concat([latin('parameters\0'), Buffer.from(text, 'utf8')]))),
  zTXt: (png, text) => withChunk(png, createPngChunk('zTXt', Buffer.concat([latin('parameters\0\0'), deflateSync(Buffer.from(text, 'utf8'))]))),
  iTXt: (png, text) => withChunk(png, createPngChunk('iTXt', Buffer.concat([latin('parameters\0\0\0\0\0'), Buffer.from(text, 'utf8')]))),
};
const PROMPT = 'a cat, 猫\nNegative prompt: lowres\nSteps: 20, Sampler: Euler a, CFG scale: 7, Seed: 1, Size: 8x8';

describe('Convert', () => {
  it('makes every format, keeps the sources and leaves a scan nothing to correct', async () => {
    h.write('final/ページ.png', await image('#c94f4f'));
    h.write('final/Страница.webp', await image('#3f7fbf', 50, 30, 'webp'));
    await h.scan();
    const before = h.files();
    const jobs = [];
    for (const format of FORMATS.filter((name) => name !== 'png')) {
      const id = await h.apply('convert', ['final/ページ.png'], convert(format));
      const job = await h.succeeded(id);
      expect(job).toMatchObject({
        result: null, planned: { requested: 1, format, originals: 'keep' },
        report: { state: 'published', detail: 'available', summary: { operation: 'convert_create', outputs: 1, sources: 1, registered: true, counts: { published: 1 } } },
      });
      jobs.push(id);
      const made = await (format === 'bmp' ? { format: 'bmp' } : sharp(h.read(`final/ページ.${format}`)).metadata());
      expect(made.format).toBe({ jpg: 'jpeg' }[format] ?? format);
      expect(h.asset(`final/ページ.${format}`)).toMatchObject({ is_present: 1, size_bytes: h.read(`final/ページ.${format}`).length });
    }
    expect(h.read('final/ページ.bmp').subarray(0, 2).toString()).toBe('BM');
    // To its own extension an image is written anew in its own place.
    const source = h.asset('final/ページ.png');
    await h.succeeded(await h.apply('convert', ['final/ページ.png'], convert('png')));
    expect(h.asset('final/ページ.png')).toMatchObject({ id: source.id, source_generation: source.source_generation + 1 });
    expect(Object.entries(h.files()).filter(([name]) => name in before && name !== 'final/ページ.png')).toEqual(Object.entries(before).filter(([name]) => name !== 'final/ページ.png'));
    expect(await h.scan()).toMatchObject(unchanged);
    const [item] = await h.section(jobs[0], 'artifacts');
    expect(item).toMatchObject({ asset_id: source.id, path: 'final/ページ.jpg', state: 'published', settings: { format: 'jpg', original_handling: 'keep', original: null, quality: 80 } });
    expect(await h.section(jobs[0], 'identities')).toMatchObject([{ role: 'asset', entity_id: h.asset('final/ページ.jpg').id }]);
    h.nothingLeft();
    await h.nothingHeld();
  });

  it('moves or deletes its originals with what refers to them, and deletes none that a published release has', async () => {
    for (const name of ['a.png', 'b.png', 'c.png', 'd.png']) h.write(`final/${name}`, await image('#5f9e4f', 20, 20));
    await h.scan();
    const ids = h.ids();
    const moved = await h.succeeded(await h.apply('convert', ['final/a.png', 'final/b.png'], convert('webp', 'move')));
    expect(moved.planned).toEqual({ requested: 2, format: 'webp', originals: 'move' });
    expect(h.asset('final/originals/a.png').id).toBe(ids['final/a.png']);
    expect(['final/a.png', 'final/b.png'].some(h.exists)).toBe(false);
    await h.succeeded(await h.apply('convert', ['final/c.png'], convert('webp', 'delete')));
    expect([h.exists('final/c.png'), h.rows('SELECT 1 FROM assets WHERE id = ?', ids['final/c.png']).length]).toEqual([false, 0]);
    expect(await h.scan()).toMatchObject(unchanged);

    // Published before: refused as it is planned, with nothing rendered.
    const release = h.publish('final/d.png');
    const runs = h.codecRuns().length;
    const refused = await h.post('convert/apply', ['final/d.png'], convert('webp', 'delete')).expect(409);
    expect(refused.body.error.code).toBe('PUBLISHED_RELEASE_PROTECTED');
    expect(h.codecRuns()).toHaveLength(runs);
    // Published between its plan and its run: ended before anything was done.
    h.db.prepare('DELETE FROM releases WHERE id = ?').run(release);
    h.afterPlan = () => h.publish('final/d.png');
    const late = await h.ended(await h.apply('convert', ['final/d.png'], convert('webp', 'delete')));
    expect(late).toMatchObject({ state: 'failed', error: { code: 'PUBLISHED_RELEASE_PROTECTED', message: expect.stringContaining('nothing was changed') } });
    expect(late.report).toBeUndefined();
    h.afterPlan = null;
    // A release keeps no image from being converted beside it.
    await h.succeeded(await h.apply('convert', ['final/d.png'], convert('webp')));
    expect(h.exists('final/d.png') && h.exists('final/d.webp')).toBe(true);
    h.nothingLeft();
    await h.nothingHeld();
  });

  it('is taken back whole where a destination was taken, and tells which', async () => {
    for (const name of ['a.png', 'b.png']) h.write(name, await image('#225577', 20, 20));
    await h.scan();
    const before = h.files();
    h.holdCodec();
    const id = await h.apply('convert', ['a.png', 'b.png'], convert('webp', 'delete'));
    await h.staged();
    h.write('b.webp', 'somebody else\'s 画像');
    h.releaseCodec();
    const job = await h.ended(id);
    expect(job).toMatchObject({ state: 'failed', report: { summary: { state: 'failed', registered: null, counts: { published: 0, not_published: 2 } } } });
    expect((await h.section(id, 'artifacts'))[1]).toMatchObject({ path: 'b.webp', state: 'not_published', reason: 'occupied' });
    expect((await h.section(id, 'diagnostics')).map(({ text }) => text).join()).toContain('b.webp');
    h.remove('b.webp');
    expect(h.files()).toEqual(before);
    expect(await h.scan()).toMatchObject(unchanged);
    h.nothingLeft();
    await h.nothingHeld();
  });
});

describe('Workflow Prompt', () => {
  it('edits every kind of text chunk in place, in a published release too, and says what it left alone and why', async () => {
    const plain = await image('#884422', 8, 8);
    const names = Object.keys(prompted).map((kind) => `final/${kind}.png`);
    for (const [index, kind] of Object.keys(prompted).entries()) h.write(names[index], prompted[kind](plain, PROMPT));
    h.write('final/same.png', prompted.tEXt(plain, PROMPT.replace('猫', '猫, ink 墨')));
    h.write('final/gone.png', prompted.tEXt(plain, PROMPT));
    await h.scan();
    h.publish(names[0]);
    const ids = h.ids();
    const before = Object.fromEntries(names.map((name) => [name, h.read(name)]));
    const rules = { positive: { rules: [{ type: 'replace', search: 'a cat, 猫\n', replacement: 'a cat, 猫\n' }, { type: 'replace', search: 'a cat', replacement: 'a dog 犬' }] }, negative: { rules: [] } };
    // One that loses its prompt between the plan and the edit is left alone.
    h.write('final/same.png', prompted.tEXt(plain, PROMPT.replace('a cat', 'a bird')));
    await h.scan();
    h.afterPlan = () => h.write('final/gone.png', plain);
    const id = await h.apply('workflow-prompt', [...names, 'final/same.png', 'final/gone.png'], rules);
    const job = await h.succeeded(id);
    h.afterPlan = null;
    expect(job.report.summary).toMatchObject({ operation: 'workflow_prompt_edit', counts: { replaced: 3, unchanged: 2, published: 0 }, registered: true });
    const told = await h.section(id, 'artifacts');
    expect(told.filter(({ state }) => state === 'unchanged').map(({ asset_id: asset, path, detail }) => [asset, path, detail])).toEqual([
      [ids['final/same.png'], 'final/same.png', 'NO_PROMPT_CHANGES'], [ids['final/gone.png'], 'final/gone.png', 'NO_WORKFLOW_METADATA'],
    ]);
    for (const [index, kind] of Object.keys(prompted).entries()) {
      const edited = h.read(names[index]);
      // Exactly what the editor makes of it, its own text in it once.
      expect(edited.equals(editWorkflowPromptsInPng(before[names[index]], rules).buffer), kind).toBe(true);
      expect(parsePngChunks(edited).filter(({ type }) => Object.keys(prompted).includes(type))).toHaveLength(1);
      expect(edited.subarray(0, 8).equals(PNG_SIGNATURE)).toBe(true);
      expect(h.asset(names[index])).toMatchObject({ id: ids[names[index]], size_bytes: edited.length, source_generation: 1 });
    }
    expect(h.rows('SELECT count(*) AS n FROM release_assets')).toEqual([{ n: 1 }]);
    // The rows say what is there: a scan finds nothing to correct.
    expect(await h.scan()).toMatchObject(unchanged);
    expect(await h.scan()).toMatchObject(unchanged);
    h.nothingLeft();
    await h.nothingHeld();
  });
});

describe('queued Rename', () => {
  it('is planned and carried out by Core as one job, two files taking each other\'s names, or refused whole', async () => {
    for (const name of ['a.png', 'b.png', 'c.png']) h.write(`final/${name}`, await image('#442266', 10, 10));
    await h.scan();
    const ids = h.ids();
    const renames = (pairs) => ({ renames: pairs.map(([name, basename]) => ({ assetId: ids[`final/${name}`], basename })) });
    const swap = renames([['a.png', 'b'], ['b.png', 'a']]);
    const plan = await h.post('rename/plan', ['final/a.png', 'final/b.png'], swap).expect(200);
    expect(plan.body.plan.items.map(({ status }) => status)).toEqual(['ready', 'ready']);
    const [a, b] = [h.sha256('final/a.png'), h.sha256('final/b.png')];
    const job = await h.succeeded(await h.apply('rename', ['final/a.png', 'final/b.png'], swap));
    expect(job.result).toEqual({ result: { requestedCount: 2, changedCount: 2 }, refreshUrl: `/projects/${h.project.id}/assets` });
    expect([h.sha256('final/b.png'), h.sha256('final/a.png')]).toEqual([a, b]);
    expect([h.asset('final/b.png').id, h.asset('final/a.png').id]).toEqual([ids['final/a.png'], ids['final/b.png']]);
    // Taken already, as the plan says; and taken only once it was planned.
    expect((await h.post('rename/apply', ['final/c.png'], renames([['c.png', 'a']]))).status).toBe(409);
    h.afterPlan = () => h.write('final/new.png', 'taken');
    const late = await h.ended(await h.apply('rename', ['final/c.png'], renames([['c.png', 'new']])));
    expect(late).toMatchObject({ state: 'failed', error: { code: expect.any(String) } });
    expect([h.exists('final/c.png'), h.read('final/new.png').toString()]).toEqual([true, 'taken']);
    h.nothingLeft();
    await h.nothingHeld();
  });
});

describe('what a page is told', () => {
  it('of a Watermark with nothing to make: what was skipped, and no report', async () => {
    const watermarkId = await h.watermark();
    h.write('final/a.png', await image('#aa8800'));
    await h.scan();
    // Made by another once the Preview was accepted.
    h.beforePlan = () => h.write('wm/a_wm.png', 'there already');
    const id = await h.apply('watermark', ['final/a.png'], { mode: 'custom', watermarkId, outputCategorySlug: 'wm', primaryFormat: 'png', resizedFormat: null, overwrite: false, deleteSource: true });
    const job = await h.succeeded(id);
    expect(job).toEqual({ id, state: 'succeeded', progress: null, result: null, error: null, planned: { requested: 1, images: 0, archives: 0, skipped: 1, removed: 0 } });
    await request(h.app).get(`/processing/jobs/${id}/report`).query({ section: 'artifacts' }).expect(404);
    expect(h.codecRuns()).toEqual([]);
    expect(h.exists('final/a.png') && h.read('wm/a_wm.png').toString()).toBe('there already');
    await h.nothingHeld();
  });

  it('of a job that could not begin: why, and that nothing was changed', async () => {
    for (const name of ['a.png', 'b.png', 'c.png']) h.write(name, await image('#aa8800', 20, 20));
    await h.scan();
    const before = h.files();
    // Gone as it is planned, and gone once it was.
    const deleted = h.ids()['b.png'];
    h.afterPlan = () => h.db.prepare('UPDATE assets SET is_present = 0 WHERE id = ?').run(deleted);
    for (const [operation, options] of [['convert', convert('webp')], ['archive', { setName: 'pages' }]]) {
      h.db.prepare('UPDATE assets SET is_present = 1 WHERE id = ?').run(deleted);
      const job = await h.ended(await h.apply(operation, ['a.png', 'b.png'], options));
      expect(job).toMatchObject({ state: 'failed', result: null, error: { code: 'PROCESSING_STALE', message: expect.stringContaining('nothing was changed') } });
      expect(job.report).toBeUndefined();
    }
    h.afterPlan = null;
    h.db.prepare('UPDATE assets SET is_present = 1 WHERE id = ?').run(deleted);

    // A file that pending recovery protects, of whichever operation.
    const held = randomBytes(16).toString('hex');
    h.db.prepare(`INSERT INTO native_operations (operation_id, generation, label, project_id, root_label, private_dir, phase, created_at, updated_at)
      VALUES (?, ?, 'Fixture', ?, 'projects', ?, 'attention', 1, 1)`).run(held, databaseGeneration(h.db), h.project.id, `op-${held}`);
    h.db.prepare(`INSERT INTO native_operation_items (operation_id, ordinal, effect, path, state, pending) VALUES (?, 0, 'replace', 'c.png', 'uncertain', 1)`).run(held);
    for (const [operation, options] of [['convert', convert('webp')], ['archive', { setName: 'pages' }]]) {
      const job = await h.ended(await h.apply(operation, ['a.png', 'c.png'], options));
      expect(job).toMatchObject({ state: 'failed', error: { code: 'NATIVE_PATH_PENDING', message: expect.stringMatching(/nothing was changed\. Check Recovery Details/) } });
    }
    expect(h.files()).toEqual(before);
    expect(h.codecRuns()).toEqual([]);
  });

  it('of a project a former processing writer left closed: that recovery is required, by Core alone', async () => {
    h.write('a.png', await image('#aa8800', 20, 20));
    await h.scan();
    requireRecovery(h.db, h.project.id);
    for (const mode of ['plan', 'apply']) {
      for (const [operation, options] of [['convert', convert('webp')], ['archive', { setName: 'x' }], ['rename', { renames: [{ assetId: h.ids()['a.png'], basename: 'b' }] }]]) {
        const { body } = await h.post(`${operation}/${mode}`, ['a.png'], options).expect(409);
        expect(body.error.code).toBe('PROCESSING_RECOVERY_REQUIRED');
      }
    }
    // A scan synchronizes the index and settles nothing of recovery's.
    for (const trigger of ['manual', 'processing-refresh']) {
      // eslint-disable-next-line no-await-in-loop
      await request(h.app).post(`/projects/${h.project.id}/scan`).set('Accept', 'application/json').send({ trigger }).expect(200);
    }
    const { body } = await request(h.app).get(`/projects/${h.project.id}/assets/processing/recovery`).expect(200);
    expect(body).toMatchObject({ unadoptedLegacy: { records: 1, files: 0, restrictsProcessing: true }, entries: [] });
    h.db.prepare("DELETE FROM app_meta WHERE key LIKE 'processing.recovery_required%'").run();
    await h.succeeded(await h.apply('convert', ['a.png'], convert('webp')));
    await h.nothingHeld();
  });
});

describe('all five together (CODEC-01)', () => {
  it('saturate the codec and hold up nothing: a worker stays free, and everything else is answered, in both orders', async () => {
    const watermarkId = await h.watermark();
    const many = Array.from({ length: 30 }, (_, n) => `many/${String(n).padStart(2, '0')}.png`);
    for (const [n, name] of many.entries()) h.write(name, prompted.tEXt(await image('#446688', 24 + n, 24), PROMPT));
    for (const name of ['x.png', 'y.png', 'z.png', 'w.png', 'v.png']) h.write(`free/${name}`, await image('#664488', 12, 12));
    h.write('free/doc.kra', makeZip([{ name: 'mergedimage.png', data: await image('#123456', 10, 10), compression: 'deflate' }]));
    await h.scan();
    const ids = h.ids();
    const others = async (round) => {
      const began = Date.now();
      const [x, y, z] = [['x.png', 'y.png', 'z.png'], ['w.png', 'v.png', null]][round];
      await h.clients.assets.renameAssetBasename(h.project.id, ids[`free/${x}`], `renamed-${round}`);
      await h.clients.directories.add(h.row(), { displayName: `Extra ${round}`, slug: `extra-${round}` });
      await h.clients.assets.moveAssets(h.project.id, [ids[`free/${y}`]], h.category(`extra-${round}`).id);
      if (z) await h.clients.assets.deleteAssets(h.project.id, [ids[`free/${z}`]]);
      expect(await h.scan()).toMatchObject({ added: 0, removed: 0 });
      const release = h.db.prepare("INSERT INTO releases (project_id, title, description, notes) VALUES (?, 'Beside', '', '')").run(h.project.id).lastInsertRowid;
      await request(h.app).post(`/releases/${release}/archive`).type('form').send({ returnTo: '/' }).expect(302);
      return Date.now() - began;
    };

    h.holdCodec();
    const jobs = [];
    for (let n = 0; n < many.length; n += 6) {
      jobs.push(await h.apply('archive', [many[n]], { archives: [{ archiveFormat: 'cb7', imageFormat: 'jpeg', quality: 80, setName: `set-${n}` }] }));
      jobs.push(await h.apply('watermark', [many[n + 1]], { mode: 'custom', watermarkId, outputCategorySlug: 'wm', primaryFormat: 'webp', resizedFormat: null, makeCbz: true, setName: `wm-${n}`, deleteSource: n % 12 === 0 }));
      jobs.push(await h.apply('convert', [many[n + 2]], convert('webp', ['keep', 'move', 'delete'][(n / 6) % 3])));
      jobs.push(await h.apply('convert', [many[n + 3]], convert('jpg')));
      jobs.push(await h.apply('workflow-prompt', [many[n + 4]], RULES));
    }
    const krita = h.clients.krita.selectPrimaryImage(h.project.id, ids['free/doc.kra']);
    krita.catch(() => {});
    await vi.waitFor(async () => expect((await h.engine()).codec_active).toBe(3), WAIT);
    // At most three codecs run on four workers, however much waits for one.
    await new Promise((resolve) => { setTimeout(resolve, 300); });
    expect(await h.engine()).toMatchObject({ codec_active: 3 });
    expect(h.codecRuns()).toHaveLength(3);
    // A Rename runs no codec, and ends beside all of them.
    const renamed = await h.succeeded(await h.apply('rename', [many[5]], { renames: [{ assetId: ids[many[5]], basename: 'apart' }] }));
    expect(renamed.result.result.changedCount).toBe(1);
    const began = Date.now();
    const answers = await Promise.all(Array.from({ length: 50 }, (_, n) => request(h.app).get(`/processing/jobs/${jobs[n % jobs.length]}`)));
    expect(answers.every(({ status }) => status === 200 || status === 503)).toBe(true);
    expect(Date.now() - began).toBeLessThan(10_000);
    expect(await others(0)).toBeLessThan(15_000);
    expect(h.codecRuns()).toHaveLength(3);
    // The other order: the project's other work first, then more processing.
    const beside = others(1);
    jobs.push(await h.apply('convert', [many[11]], convert('gif')));
    expect(await beside).toBeLessThan(15_000);
    expect((await h.status(jobs[0])).state).toBe('running');
    h.releaseCodec();
    for (const id of jobs) await h.succeeded(id);
    expect(await krita).toMatchObject({ project_id: h.project.id });
    expect(new Set(h.codecRuns().map((line) => line.split(' ')[1]))).toEqual(new Set([
      'archive_render', 'sevenzip_encode', 'convert_render', 'krita_merged_probe', 'prompt_edit', 'watermark_prepare', 'watermark_render', 'zip_encode', 'zip_inspect',
    ]));
    h.nothingLeft();
    await h.nothingHeld();
  });

  it('keep what concerns the same files apart, in both orders, and end each in a known outcome', async () => {
    const watermarkId = await h.watermark();
    for (let n = 0; n < 8; n += 1) h.write(`s/${n}.png`, prompted.tEXt(await image('#334455', 20 + n, 20), PROMPT));
    await h.scan();
    const ids = h.ids();
    const code = (error) => error?.code ?? error?.disposition ?? error;
    // Processing first: an action on its source is refused, or waits for it.
    for (const [operation, name, options] of [
      ['convert', 's/0.png', convert('webp', 'delete')], ['workflow-prompt', 's/1.png', RULES],
      ['archive', 's/2.png', { setName: 'two' }],
      ['watermark', 's/3.png', { mode: 'custom', watermarkId, outputCategorySlug: 'wm', primaryFormat: 'png', resizedFormat: null, deleteSource: true }],
    ]) {
      const runs = h.codecRuns().length;
      h.holdCodec();
      const id = await h.apply(operation, [name], options);
      await h.staged(runs);
      const rename = await h.clients.assets.renameAssetBasename(h.project.id, ids[name], `taken-${operation}`).then(() => 'renamed', code);
      expect(['PROJECT_BUSY', 'NATIVE_PATH_PENDING'], `${operation}: ${rename}`).toContain(rename);
      h.releaseCodec();
      await h.succeeded(id);
      expect(h.exists(`s/taken-${operation}.png`)).toBe(false);
    }
    // Two operations of processing that want one destination: one has it.
    h.holdCodec();
    const runs = h.codecRuns().length;
    const both = [await h.apply('convert', ['s/4.png'], convert('webp')), await h.apply('convert', ['s/4.png'], convert('webp'))];
    await h.staged(runs);
    h.releaseCodec();
    const ends = await Promise.all(both.map(h.ended));
    expect(ends.map(({ state }) => state).sort()).toEqual(['failed', 'succeeded']);
    expect(h.rows("SELECT count(*) AS n FROM assets WHERE relative_path = 's/4.webp'")).toEqual([{ n: 1 }]);
    // An action first: what wants its file finds it gone, or reads it whole.
    const acting = h.clients.assets.deleteAssets(h.project.id, [ids['s/5.png']]);
    const response = await h.post('convert/apply', ['s/5.png'], convert('webp', 'delete'));
    const outcome = response.status === 202 ? (await h.ended(response.body.jobId)).state : response.status;
    const acted = await acting.then(() => 'deleted', code);
    expect([['deleted', 'failed'], ['deleted', 404], ['deleted', 400], ['NATIVE_PATH_PENDING', 'succeeded'], ['PROJECT_BUSY', 'succeeded'], ['DELETE_PRECHECK_FAILED', 'succeeded']])
      .toContainEqual([acted, outcome]);
    expect(h.exists('s/5.png')).toBe(false);
    h.nothingLeft();
    await h.nothingHeld();
  });

  it('are killed, reaped and drained at an ordered end, and leave recovery nothing it cannot settle', async () => {
    const watermarkId = await h.watermark();
    for (let n = 0; n < 4; n += 1) h.write(`s/${n}.png`, prompted.tEXt(await image('#334455', 20 + n, 20), PROMPT));
    await h.scan();
    const before = h.files();
    h.holdCodec();
    await h.apply('convert', ['s/0.png'], convert('webp', 'move'));
    await h.apply('workflow-prompt', ['s/1.png'], RULES);
    await h.apply('archive', ['s/2.png'], { setName: 'two' });
    await h.apply('watermark', ['s/3.png'], { mode: 'custom', watermarkId, outputCategorySlug: 'wm', primaryFormat: 'png', resizedFormat: null, deleteSource: true });
    await vi.waitFor(async () => expect((await h.engine()).codec_active).toBe(3), WAIT);
    const report = await h.channel.shutdown({ budgetMs: 10_000 });
    expect(report).toMatchObject({ complete: true, unconfirmed: false, outstanding: { deliveries: 0 } });
    h.releaseCodec();
    expect(h.files()).toEqual(before);
    await vi.waitFor(() => expect(h.app.locals.processingClient.hasActiveJobs()).toBe(false), WAIT);
    await h.start();
    expect(await h.recovery.checkAgain(h.project.id)).toMatchObject({ state: 'succeeded' });
    h.nothingLeft();
    expect(h.files()).toEqual(before);
    await h.succeeded(await h.apply('convert', ['s/0.png'], convert('webp', 'move')));
  });
});
