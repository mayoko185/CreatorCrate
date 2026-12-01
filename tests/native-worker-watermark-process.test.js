// Native Watermark batch execution through the real worker's job-qualification
// composition with the codec: the Rust engine admits and schedules the batch,
// prepares each private codec input, admits and supervises one fixed codec
// run per rendition, streams each encoded image into a private stage, has it
// decoded and checked, and cleans up. Gated like the Archive process tests:
// CREATORCRATE_NATIVE_WORKER names a Linux worker built from native/, and
// CREATORCRATE_NATIVE_QUALIFICATION makes a missing worker fail the suite.
//
// Expected renditions come from the existing renderer run in this process.
import { execFileSync } from 'node:child_process';
import { createHash, randomFillSync } from 'node:crypto';
import {
  closeSync, mkdirSync, mkdtempSync, openSync, readFileSync, readdirSync, rmSync, symlinkSync, writeFileSync, writeSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';
import sharp from 'sharp';
import { afterEach, describe, expect, it } from 'vitest';
import { WorkerErrorResponse } from '../src/native/worker-protocol.js';
import { startNativeWorker } from '../src/native/worker-supervisor.js';
import {
  normalizeWatermarkOptions, prepareWatermark, renderWatermarkedImage,
} from '../src/services/watermark-engine.js';

const WORKER = process.env.CREATORCRATE_NATIVE_WORKER;
const QUALIFICATION = Boolean(process.env.CREATORCRATE_NATIVE_QUALIFICATION);
const RUN_WORKER_TESTS = Boolean(WORKER) || QUALIFICATION;
const FAULT_ADAPTER = fileURLToPath(new URL('./helpers/codec-fault-adapter.js', import.meta.url));
const FAST = { gracefulExitTimeoutMs: 30_000, terminateTimeoutMs: 1000, killTimeoutMs: 2000, stderrLimitBytes: 256 * 1024 };
const MIB = 1024 * 1024;
const LONG = 180_000;

function assertLinuxWorker() {
  if (!WORKER) throw new Error('CREATORCRATE_NATIVE_QUALIFICATION is set but CREATORCRATE_NATIVE_WORKER is not');
  const buildInfo = execFileSync(WORKER, ['--build-info'], { encoding: 'utf8' });
  if (!/^target: \S+-linux-\S+$/m.test(buildInfo)) {
    throw new Error(`native worker ${WORKER} is not a Linux creatorcrate-native-worker:\n${buildInfo}`);
  }
}

const created = [];
function makeRoots() {
  const base = mkdtempSync(path.join(tmpdir(), 'creatorcrate-watermark-test-'));
  const roots = { base, inputRoot: path.join(base, 'in'), workspaceRoot: path.join(base, 'work') };
  mkdirSync(roots.inputRoot);
  mkdirSync(roots.workspaceRoot);
  created.push(roots);
  return roots;
}
afterEach(() => {
  for (const roots of created.splice(0)) rmSync(roots.base, { recursive: true, force: true });
});

function write(roots, name, data) {
  const file = path.join(roots.inputRoot, name);
  mkdirSync(path.dirname(file), { recursive: true });
  writeFileSync(file, data);
}

function writeRandom(file, bytes) {
  const fd = openSync(file, 'wx');
  try {
    const block = Buffer.allocUnsafe(MIB);
    for (let written = 0; written < bytes;) {
      const length = Math.min(MIB, bytes - written);
      randomFillSync(block, 0, length);
      writeSync(fd, block, 0, length);
      written += length;
    }
  } finally {
    closeSync(fd);
  }
}

const digest = (bytes) => createHash('sha256').update(bytes).digest('hex');

async function photo(width, height, format, { orientation } = {}) {
  const data = Buffer.alloc(width * height * 3);
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      const at = (y * width + x) * 3;
      data[at] = (x * 255) / width;
      data[at + 1] = (y * 255) / height;
      data[at + 2] = (x + y) % 64 < 8 ? 255 : 40;
    }
  }
  let image = sharp(data, { raw: { width, height, channels: 3 } });
  image = format === 'png' ? image.png() : format === 'jpeg' ? image.jpeg({ quality: 92 }) : image.webp({ quality: 90 });
  if (orientation) image = image.withMetadata({ orientation });
  return image.toBuffer();
}

async function watermarkImage() {
  const mark = await sharp({ create: { width: 120, height: 40, channels: 4, background: { r: 250, g: 250, b: 250, alpha: 0.9 } } }).png().toBuffer();
  return sharp({ create: { width: 160, height: 80, channels: 4, background: { r: 0, g: 0, b: 0, alpha: 0 } } })
    .composite([{ input: mark, left: 20, top: 20 }]).png().toBuffer();
}

// What the worker must find: the existing renderer's rendition, decoded.
async function expectation(source, watermark, rawOptions, format, maxDimension) {
  const options = normalizeWatermarkOptions(rawOptions, { requireOutputCategory: false });
  const prepared = await prepareWatermark(watermark, sharp, options.trimWatermark);
  const { buffer } = await renderWatermarkedImage({
    baseInput: source, watermarkInput: prepared, options: { ...options, maxDimension }, outputFormat: format,
  });
  const metadata = await sharp(buffer).metadata();
  const { data, info } = await sharp(buffer).raw().toBuffer({ resolveWithObject: true });
  return {
    width: info.width, height: info.height, channels: info.channels, pixels: digest(data),
    exif: metadata.exif !== undefined, icc: metadata.icc !== undefined,
  };
}

const watermarkJob = (project, images, options = {}, watermark = 'wm.png') => ({ kind: 'watermark', project, watermark, options, images });

function codecChildren(ppid, operation = 'adapter') {
  const found = [];
  for (const name of readdirSync('/proc')) {
    if (!/^\d+$/.test(name)) continue;
    try {
      const stat = readFileSync(`/proc/${name}/stat`, 'utf8');
      const [state, parent] = stat.slice(stat.lastIndexOf(')') + 2).split(' ');
      const cmdline = readFileSync(`/proc/${name}/cmdline`, 'utf8');
      if (Number(parent) === ppid && state !== 'Z' && cmdline.includes('adapter') && cmdline.includes(operation)) found.push(Number(name));
    } catch {
      // The process ended while being read.
    }
  }
  return found;
}

function alive(pid) {
  try {
    const stat = readFileSync(`/proc/${pid}/stat`, 'utf8');
    return !/^[ZX]/.test(stat.slice(stat.lastIndexOf(')') + 2));
  } catch {
    return false;
  }
}

describe.skipIf(!RUN_WORKER_TESTS)('native Watermark execution through the compiled worker', () => {
  if (RUN_WORKER_TESTS) assertLinuxWorker();
  const start = (roots, codec = true) => startNativeWorker({
    executable: WORKER, ...FAST, qualifyJobs: { inputRoot: roots.inputRoot, workspaceRoot: roots.workspaceRoot, codec },
  });

  async function waitFor(worker, jobId, predicate, what, timeoutMs = 120_000) {
    const deadline = Date.now() + timeoutMs;
    for (;;) {
      const job = await worker.jobRequest('job_query', { job_id: jobId });
      if (predicate(job)) return job;
      if (Date.now() > deadline) throw new Error(`job ${jobId} never became ${what}: ${JSON.stringify(job)}`);
      await delay(2);
    }
  }
  const terminal = (job) => ['succeeded', 'failed', 'cancelled'].includes(job.state);
  const settle = (worker, jobId) => waitFor(worker, jobId, terminal, 'terminal');
  let submission = 0;
  const submit = (worker, job) => worker.jobRequest('job_submit', { submission: ++submission, job });
  const renditionLines = (worker) => [...worker.diagnostics().stderr.matchAll(/watermark: image (\d+)\/(\d+) (\S+): (\w+) (\d+)x(\d+)/g)];

  it('renders a mixed batch in request order exactly as the existing renderer does, then cleans up', async () => {
    const roots = makeRoots();
    const watermark = await watermarkImage();
    write(roots, 'wm.png', watermark);
    const sources = {
      'land.png': await photo(1600, 900, 'png'),
      'portrait.jpg': await photo(900, 600, 'jpeg', { orientation: 6 }),
      'square.webp': await photo(800, 800, 'webp'),
      'tall.png': await photo(500, 1400, 'png'),
    };
    for (const [name, bytes] of Object.entries(sources)) write(roots, name, bytes);
    const options = { position: 'br', opacity: 0.65, quality: 88 };
    const plan = [
      ['land.png', 'webp', null], ['portrait.jpg', 'jpeg', 500], ['square.webp', 'png', null], ['tall.png', 'jpeg', 1100],
    ];
    const images = await Promise.all(plan.map(async ([input, format, maxDimension]) => ({
      input, format, max_dimension: maxDimension, expect: await expectation(sources[input], watermark, options, format, maxDimension),
    })));
    const worker = await start(roots);
    const { job_id: jobId, kind } = await submit(worker, watermarkJob('p', images, options));
    expect(kind).toBe('watermark');
    const progress = [];
    let job;
    do {
      job = await worker.jobRequest('job_query', { job_id: jobId });
      progress.push(job.progress.completed);
      await delay(2);
    } while (!terminal(job));
    expect(job).toMatchObject({ state: 'succeeded', progress: { completed: 5, total: 5 } });
    expect(progress).toEqual([...progress].sort((a, b) => a - b));
    const lines = renditionLines(worker);
    expect(lines.map(([, n, total, input, format]) => [n, total, input, format])).toEqual(
      plan.map(([input, format], index) => [String(index + 1), '4', input, format]),
    );
    // The EXIF-rotated portrait is upright and resized.
    expect(lines[1].slice(5, 7)).toEqual(['333', '500']);
    const stderr = worker.diagnostics().stderr;
    const runs = [...stderr.matchAll(/codec (watermark_prepare|watermark_render|image_inspect) pid (\d+): exited with status 0, reaped/g)];
    expect(runs.map(([, operation]) => operation)).toEqual(['watermark_prepare', ...Array(4).fill(['watermark_render', 'image_inspect']).flat()]);
    for (const [, , pid] of runs) expect(alive(Number(pid))).toBe(false);
    expect(readdirSync(roots.workspaceRoot)).toEqual([]);
    expect(codecChildren(worker.pid)).toEqual([]);
    expect(await worker.jobRequest('engine_query')).toMatchObject({ codec_active: 0, settled: true });
    await worker.close();
  }, LONG);

  it('fails a rendition that differs from the renderer or an incomplete output from a successful codec', async () => {
    const roots = makeRoots();
    write(roots, 'wm.png', await watermarkImage());
    const source = await photo(400, 300, 'png');
    write(roots, 'a.png', source);
    const expect0 = await expectation(source, await watermarkImage(), {}, 'png', null);
    const worker = await start(roots);
    const wrong = { ...expect0, pixels: '0'.repeat(64) };
    const { job_id: differs } = await submit(worker, watermarkJob('p', [{ input: 'a.png', format: 'png', expect: wrong }]));
    const failed = await settle(worker, differs);
    expect(failed.state).toBe('failed');
    expect(failed.failure).toMatch(/^watermark validation of a\.png failed: the output differs from the existing renderer's/);
    const { job_id: matches } = await submit(worker, watermarkJob('p', [{ input: 'a.png', format: 'png', expect: expect0 }]));
    expect((await settle(worker, matches)).state).toBe('succeeded');
    expect(readdirSync(roots.workspaceRoot)).toEqual([]);
    await worker.close();

    const faulty = await start(roots, { node: process.execPath, adapter: FAULT_ADAPTER });
    const { job_id: incomplete } = await submit(faulty, watermarkJob('p', [{ input: 'a.png', format: 'png' }]));
    const truncated = await settle(faulty, incomplete);
    expect(truncated.state).toBe('failed');
    expect(truncated.failure).toMatch(/^codec image_inspect: exited with status 1; stderr: codec-adapter image_inspect: /);
    expect(readdirSync(roots.workspaceRoot)).toEqual([]);
    expect(codecChildren(faulty.pid)).toEqual([]);
    await faulty.close();
  }, LONG);

  it('refuses invalid requests at admission and unusable inputs in execution, without residue', async () => {
    const roots = makeRoots();
    write(roots, 'wm.png', await watermarkImage());
    write(roots, 'a.png', await photo(200, 100, 'png'));
    write(roots, 'text.png', 'not an image');
    write(roots, 'huge.png', await sharp({ create: { width: 8000, height: 8000, channels: 3, background: '#808080' } }).png({ compressionLevel: 9 }).toBuffer());
    write(roots, 'broken.png', Buffer.concat([Buffer.from('89504e470d0a1a0a', 'hex'), Buffer.from('garbage after the signature')]));
    const outside = path.join(roots.base, 'outside.png');
    writeFileSync(outside, await photo(50, 50, 'png'));
    symlinkSync(outside, path.join(roots.inputRoot, 'escape.png'));
    const worker = await start(roots);
    const image = (input, format = 'png') => [{ input, format }];
    for (const job of [
      watermarkJob('p', image('../a.png')),
      watermarkJob('p', image('/etc/passwd')),
      watermarkJob('p', image('a.png', 'gif')),
      watermarkJob('p', image('a.png'), { watermarkPath: '/srv/logo.png' }),
      watermarkJob('p', image('a.png'), { outputCategorySlug: 'wm' }),
      watermarkJob('p', Array.from({ length: 101 }, () => ({ input: 'a.png', format: 'png' }))),
      watermarkJob('p', image('a.png'), {}, '../wm.png'),
      // Watermark before resize needs every image's maximum dimension.
      watermarkJob('p', image('a.png'), { watermarkBeforeResize: true }),
      watermarkJob('p', [{ input: 'a.png', format: 'png', max_dimension: null }], { watermarkBeforeResize: true }),
      watermarkJob('p', [{ input: 'a.png', format: 'png', max_dimension: 100 }, { input: 'a.png', format: 'png' }], { watermarkBeforeResize: true }),
    ]) {
      const err = await submit(worker, job).catch((error) => error);
      expect(err).toBeInstanceOf(WorkerErrorResponse);
      expect(err.code).toBe('malformed_message');
    }
    // Refused requests allocate no job.
    expect(await worker.jobRequest('engine_query')).toMatchObject({ queued: 0, running: 0, retained: 0, codec_active: 0 });
    expect(readdirSync(roots.workspaceRoot)).toEqual([]);
    for (const [job, failure] of [
      [watermarkJob('p', image('missing.png')), /open input missing\.png: not found/],
      [watermarkJob('p', image('text.png')), /input text\.png is not a PNG, JPEG or WebP image/],
      [watermarkJob('p', image('escape.png')), /open input escape\.png: .*(escape|outside|containment)/i],
      [watermarkJob('p', image('huge.png')), /codec watermark_render: exited with status 1; stderr: .*pixel limit/i],
      [watermarkJob('p', image('broken.png')), /codec watermark_render: exited with status 1/],
      [watermarkJob('p', image('a.png'), {}, 'broken.png'), /codec watermark_prepare: exited with status 1/],
    ]) {
      const { job_id: jobId } = await submit(worker, job);
      const settled = await settle(worker, jobId);
      expect(settled.state).toBe('failed');
      expect(settled.failure).toMatch(failure);
      expect(readdirSync(roots.workspaceRoot)).toEqual([]);
    }
    expect(codecChildren(worker.pid)).toEqual([]);
    expect(readFileSync(outside).length).toBeGreaterThan(0);
    await worker.close();
  }, LONG);

  it('renders watermark-before-resize and unresized batches as the existing renderer does', async () => {
    const roots = makeRoots();
    const watermark = await watermarkImage();
    write(roots, 'wm.png', watermark);
    const sources = { 'a.png': await photo(800, 800, 'webp'), 'b.jpg': await photo(900, 600, 'jpeg', { orientation: 6 }) };
    for (const [name, bytes] of Object.entries(sources)) write(roots, name, bytes);
    const worker = await start(roots);
    for (const [options, plan, sizes] of [
      [{ position: 'c', opacity: 0.4, watermarkBeforeResize: true }, [['a.png', 'png', 300], ['b.jpg', 'jpeg', 500]], [['300', '300'], ['333', '500']]],
      [{ position: 'tl', watermarkBeforeResize: false }, [['a.png', 'webp', null], ['b.jpg', 'png', null]], [['800', '800'], ['600', '900']]],
      [{ position: 'bl' }, [['a.png', 'png', 300], ['b.jpg', 'jpeg', null]], [['300', '300'], ['600', '900']]],
    ]) {
      const before = renditionLines(worker).length;
      const images = await Promise.all(plan.map(async ([input, format, maxDimension]) => ({
        input, format, max_dimension: maxDimension, expect: await expectation(sources[input], watermark, options, format, maxDimension),
      })));
      const { job_id: jobId } = await submit(worker, watermarkJob('p', images, options));
      expect(await settle(worker, jobId)).toMatchObject({ state: 'succeeded', progress: { completed: 3, total: 3 } });
      expect(renditionLines(worker).slice(before).map((line) => line.slice(5, 7))).toEqual(sizes);
      expect(readdirSync(roots.workspaceRoot)).toEqual([]);
    }
    expect(codecChildren(worker.pid)).toEqual([]);
    await worker.close();
  }, LONG);

  it('fails a rendition whose watermark overlay would exceed the decoded bounds before producing it', async () => {
    const roots = makeRoots();
    // A 16000x10 source and a 10x200 watermark ask for a 1600x32000 overlay.
    write(roots, 'tall-wm.png', await sharp({ create: { width: 10, height: 200, channels: 4, background: { r: 30, g: 60, b: 200, alpha: 1 } } }).png().toBuffer());
    write(roots, 'strip.png', await sharp({ create: { width: 16_000, height: 10, channels: 3, background: '#b0b0b0' } }).png().toBuffer());
    write(roots, 'a.png', await photo(200, 100, 'png'));
    const worker = await start(roots);
    for (const [options, maxDimension] of [[{ scale: 4, scaleBasis: 'width' }, null], [{ scaleBasis: 'width', watermarkBeforeResize: true }, 1000]]) {
      const images = [{ input: 'a.png', format: 'png' }, { input: 'strip.png', format: 'png', max_dimension: maxDimension }];
      // A maximum that does not shrink a.png: the renderer composites after
      // any resize in the same pipeline, so its 20x100 overlay needs the
      // full 200x100 canvas.
      if (options.watermarkBeforeResize) images[0].max_dimension = 200;
      const { job_id: jobId } = await submit(worker, watermarkJob('p', images, options, 'tall-wm.png'));
      const failed = await settle(worker, jobId);
      expect(failed.state).toBe('failed');
      expect(failed.failure).toMatch(/^codec watermark_render: exited with status 1; stderr: codec-adapter watermark_render: .*a resize to 1600x32000 is outside 1 to 16384 pixels per side/);
      // The first image was rendered and validated; the second failed.
      expect(failed.progress.completed).toBeLessThan(failed.progress.total);
      expect(readdirSync(roots.workspaceRoot)).toEqual([]);
    }
    const stderr = worker.diagnostics().stderr;
    const renders = [...stderr.matchAll(/codec watermark_render pid (\d+): exited with status (\d+), reaped/g)];
    expect(renders.map(([, , status]) => status)).toEqual(['0', '1', '0', '1']);
    for (const [, pid] of renders) expect(alive(Number(pid))).toBe(false);
    expect(codecChildren(worker.pid)).toEqual([]);
    expect(await worker.jobRequest('engine_query')).toMatchObject({ codec_active: 0, running: 0 });
    await worker.close();
  }, LONG);

  it('stops a batch between renditions and kills an active rendition, reaping its codec', async () => {
    const roots = makeRoots();
    write(roots, 'wm.png', await watermarkImage());
    write(roots, 'big.jpg', await photo(4000, 3000, 'jpeg'));
    const worker = await start(roots);
    const batch = Array.from({ length: 8 }, () => ({ input: 'big.jpg', format: 'png' }));

    // Between renditions: stop once the first image has been validated.
    const { job_id: between } = await submit(worker, watermarkJob('p', batch));
    await waitFor(worker, between, (job) => job.progress.completed >= 2, 'one image rendered');
    expect((await worker.jobRequest('job_cancel', { job_id: between })).stop_requested).toBe(true);
    const stopped = await settle(worker, between);
    expect(stopped.state).toBe('cancelled');
    expect(stopped.progress.completed).toBeLessThan(stopped.progress.total);
    expect(renditionLines(worker).length).toBeLessThan(8);
    expect(readdirSync(roots.workspaceRoot)).toEqual([]);

    // During a rendition: its codec is killed and reaped before the job settles.
    const { job_id: active } = await submit(worker, watermarkJob('p', batch));
    let renderPid;
    for (let i = 0; i < 60_000 && !renderPid; i++) {
      [renderPid] = codecChildren(worker.pid, 'watermark_render');
      if (!renderPid) await delay(1);
    }
    expect(renderPid).toBeGreaterThan(0);
    expect((await worker.jobRequest('job_cancel', { job_id: active })).stop_requested).toBe(true);
    expect((await settle(worker, active)).state).toBe('cancelled');
    expect(alive(renderPid)).toBe(false);
    expect(worker.diagnostics().stderr).toMatch(new RegExp(`codec watermark_render pid ${renderPid}: was terminated by signal 9, reaped; .*; stopped`));
    expect(codecChildren(worker.pid)).toEqual([]);
    expect(readdirSync(roots.workspaceRoot)).toEqual([]);
    expect(await worker.jobRequest('engine_query')).toMatchObject({ codec_active: 0, settled: true });
    await worker.close();
  }, LONG);

  it('shares one codec grant with Archive: waiting jobs of either kind can be cancelled', async () => {
    const roots = makeRoots();
    write(roots, 'wm.png', await watermarkImage());
    write(roots, 'big.jpg', await photo(4000, 3000, 'jpeg'));
    write(roots, 'small.png', await photo(200, 100, 'png'));
    writeRandom(path.join(roots.inputRoot, 'big.bin'), 192 * MIB);
    write(roots, 'page.bin', 'page');
    const worker = await start(roots);
    let maxActive = 0;
    let maxChildren = 0;
    const sample = async () => {
      const engine = await worker.jobRequest('engine_query');
      maxActive = Math.max(maxActive, engine.codec_active);
      maxChildren = Math.max(maxChildren, codecChildren(worker.pid).length);
      return engine;
    };

    // An Archive job holds the codec; a Watermark job waits for it.
    const { job_id: archive } = await submit(worker, { kind: 'archive', project: 'a', format: 'zip', entries: [{ input: 'big.bin', name: 'big.jpg' }] });
    await waitFor(worker, archive, (job) => job.progress.completed > job.progress.total / 2, 'encoding');
    const { job_id: waiting } = await submit(worker, watermarkJob('b', [{ input: 'small.png', format: 'png' }]));
    for (let i = 0; i < 200; i++) {
      await sample();
      await delay(5);
    }
    expect(await sample()).toMatchObject({ running: 2, codec_active: 1 });
    expect((await worker.jobRequest('job_query', { job_id: waiting })).progress).toMatchObject({ completed: 0, total: 2 });
    expect(codecChildren(worker.pid, 'watermark_')).toEqual([]);
    expect((await worker.jobRequest('job_cancel', { job_id: waiting })).stop_requested).toBe(true);
    expect((await settle(worker, waiting)).state).toBe('cancelled');
    expect((await worker.jobRequest('job_query', { job_id: archive })).state).toBe('running');
    await worker.jobRequest('job_cancel', { job_id: archive });
    expect((await settle(worker, archive)).state).toBe('cancelled');

    // A Watermark job holds the codec; an Archive job waits for it.
    const { job_id: marking } = await submit(worker, watermarkJob('a', Array.from({ length: 6 }, () => ({ input: 'big.jpg', format: 'png' }))));
    for (let i = 0; i < 60_000 && codecChildren(worker.pid, 'watermark_render').length === 0; i++) await delay(1);
    const { job_id: archiveWaiting } = await submit(worker, { kind: 'archive', project: 'b', format: 'zip', entries: [{ input: 'page.bin', name: 'p' }] });
    // Renditions take far longer than the short gap between them in which
    // the grant is free, so the prepared archive is waiting when cancelled.
    const observed = await waitFor(worker, archiveWaiting, (job) => job.progress.total > 0 && job.progress.completed === job.progress.total / 2, 'prepared');
    expect(observed.state).toBe('running');
    expect(await sample()).toMatchObject({ running: 2, codec_active: 1 });
    expect(codecChildren(worker.pid, 'zip_')).toEqual([]);
    expect((await worker.jobRequest('job_cancel', { job_id: archiveWaiting })).stop_requested).toBe(true);
    expect((await settle(worker, archiveWaiting)).state).toBe('cancelled');
    await worker.jobRequest('job_cancel', { job_id: marking });
    expect((await settle(worker, marking)).state).toBe('cancelled');
    expect(maxActive).toBe(1);
    expect(maxChildren).toBe(1);
    expect(codecChildren(worker.pid)).toEqual([]);
    expect(readdirSync(roots.workspaceRoot)).toEqual([]);
    await worker.close();
  }, LONG);
});
