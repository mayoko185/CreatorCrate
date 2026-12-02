// Ranged-read and decoder-input feasibility with the compiled Rust worker,
// gated like the other native process suites: CREATORCRATE_NATIVE_WORKER names
// a Linux worker built from native/, and CREATORCRATE_NATIVE_QUALIFICATION
// makes a missing or unusable worker fail the suite instead of skipping it.
// CREATORCRATE_NATIVE_READ_ROOT optionally names the directory, for example on
// an SMB share, under which the fixtures are created.
//
// The HTTP adapter below is test-only. It keeps the existing HTTP range
// semantics (parseSingleByteRange) and response headers in Node, while the
// worker opens the source beneath the root, reports the opened handle's size
// and streams exactly the requested window over a dedicated pipe. Node never
// opens the source path, and no payload crosses the control protocol.
import { execFileSync, spawn } from 'node:child_process';
import { createHash, randomBytes } from 'node:crypto';
import { once } from 'node:events';
import { readFileSync, readlinkSync, readdirSync } from 'node:fs';
import { mkdtemp, rm, symlink, writeFile } from 'node:fs/promises';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';
import { afterEach, describe, expect, it } from 'vitest';
import yazl from 'yazl';
import { parseSingleByteRange } from '../src/services/media-service.js';

const WORKER = process.env.CREATORCRATE_NATIVE_WORKER;
const QUALIFICATION = Boolean(process.env.CREATORCRATE_NATIVE_QUALIFICATION);
const RUN_WORKER_TESTS = Boolean(WORKER) || QUALIFICATION;
const FIXTURE_PARENT = process.env.CREATORCRATE_NATIVE_READ_ROOT || os.tmpdir();
const ADAPTER = fileURLToPath(new URL('../src/native/codec-adapter.js', import.meta.url));
const MIB = 1024 * 1024;

function checkWorker() {
  if (!WORKER) {
    throw new Error('CREATORCRATE_NATIVE_QUALIFICATION is set but CREATORCRATE_NATIVE_WORKER is not');
  }
  const buildInfo = execFileSync(WORKER, ['--build-info'], { encoding: 'utf8' });
  if (!/^target: \S+-linux-\S+$/m.test(buildInfo)) {
    throw new Error(`native worker ${WORKER} is not a Linux worker:\n${buildInfo}`);
  }
}

function sha256(bytes) {
  return createHash('sha256').update(bytes).digest('hex');
}

/** Exit code and complete standard error of a child, once it has exited. */
function settlement(child) {
  let stderr = '';
  child.stderr.setEncoding('utf8');
  child.stderr.on('data', (chunk) => { stderr += chunk; });
  return new Promise((resolve) => {
    child.once('close', (code, signal) => resolve({ code, signal, stderr }));
  });
}

/**
 * A test-only HTTP server whose response bodies come from the worker. Each
 * request spawns one worker invocation; `workers` records each child and its
 * settlement so tests can observe the native side.
 */
async function startRangeServer(root) {
  const workers = [];
  const server = http.createServer(async (req, res) => {
    const relative = decodeURIComponent(req.url.slice(1));
    const child = spawn(WORKER, ['--qualify-range-read', root, relative], { stdio: ['pipe', 'pipe', 'pipe'] });
    const settled = settlement(child);
    workers.push({ child, settled });
    // A client can leave while the worker is still opening, so disconnects
    // are watched from the start. Before the transfer, ending standard input
    // without a request line makes the worker release its input and exit;
    // during it, only the pipe is closed: the worker sees the broken pipe
    // between chunks, releases its input and exits by itself. Either way the
    // worker's own settlement, not the closed pipe, says its reads are over.
    let transferring = false;
    let gone = false;
    const disconnect = () => {
      if (res.writableFinished) return;
      gone = true;
      if (transferring) child.stdout.destroy();
      else if (!child.stdin.writableEnded) child.stdin.end();
    };
    res.once('close', disconnect);
    if (res.destroyed) disconnect();
    // The worker writes only its header before it reads the request line,
    // so the first output is exactly that line.
    let header = '';
    const opened = await new Promise((resolve) => {
      const onHeader = (chunk) => {
        header += chunk.toString('latin1');
        if (!header.endsWith('\n')) return;
        child.stdout.off('data', onHeader);
        child.stdout.pause();
        resolve(true);
      };
      child.stdout.on('data', onHeader);
      settled.then(() => resolve(false));
    });
    if (gone) return;
    const size = opened ? Number(/^size (\d+)\n$/.exec(header)?.[1]) : NaN;
    if (!Number.isSafeInteger(size)) {
      res.writeHead(404, { 'Content-Length': '0' });
      res.end();
      return;
    }
    const range = parseSingleByteRange(req.headers.range, size);
    if (range?.unsatisfiable) {
      child.stdin.end('none\n');
      res.writeHead(416, { 'Content-Range': `bytes */${size}`, 'Content-Length': '0', 'Accept-Ranges': 'bytes' });
      res.end();
      return;
    }
    const start = range ? range.start : 0;
    const length = range ? range.end - range.start + 1 : size;
    transferring = true;
    child.stdin.end(`${start} ${length}\n`);
    const headers = { 'Content-Length': String(length), 'Accept-Ranges': 'bytes' };
    if (range) headers['Content-Range'] = `bytes ${range.start}-${range.end}/${size}`;
    res.writeHead(range ? 206 : 200, headers);
    // pipe() pauses the worker's pipe while the response is backpressured.
    child.stdout.pipe(res);
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const { port } = server.address();
  return {
    workers,
    url: (name) => `http://127.0.0.1:${port}/${encodeURIComponent(name)}`,
    close: () => new Promise((resolve) => server.close(resolve)),
  };
}

function get(url, headers = {}) {
  return new Promise((resolve, reject) => {
    http.get(url, { headers }, (res) => {
      const chunks = [];
      res.on('data', (chunk) => chunks.push(chunk));
      res.on('end', () => resolve({ status: res.statusCode, headers: res.headers, body: Buffer.concat(chunks) }));
      res.on('error', reject);
    }).on('error', reject);
  });
}

function procStatus(pid, field) {
  const status = readFileSync(`/proc/${pid}/status`, 'utf8');
  return Number(new RegExp(`^${field}:\\s+(\\d+)`, 'm').exec(status)?.[1]);
}

/** Whether `pid` holds an open descriptor on `file`. */
function holds(pid, file) {
  return readdirSync(`/proc/${pid}/fd`).some((fd) => {
    try { return readlinkSync(`/proc/${pid}/fd/${fd}`) === file; } catch { return false; }
  });
}

/** Whether symbolic links can be created under `dir` (not on the reference SMB share). */
async function tryLink(target, link) {
  try {
    await symlink(target, link);
    return true;
  } catch (err) {
    if (['EOPNOTSUPP', 'ENOTSUP', 'EPERM'].includes(err.code)) return false;
    throw err;
  }
}

describe.skipIf(!RUN_WORKER_TESTS)('native ranged reads and decoder input with the compiled worker', () => {
  if (RUN_WORKER_TESTS) checkWorker();

  const cleanups = [];
  afterEach(async () => {
    while (cleanups.length) await cleanups.pop()();
  });

  async function scratch() {
    const dir = await mkdtemp(path.join(FIXTURE_PARENT, 'creatorcrate-read-'));
    cleanups.push(() => rm(dir, { recursive: true, force: true }));
    return dir;
  }

  async function server(root) {
    const started = await startRangeServer(root);
    cleanups.push(async () => {
      await started.close();
      // Every worker must have settled before its fixtures are removed.
      await Promise.all(started.workers.map((worker) => worker.settled));
    });
    return started;
  }

  it('answers full, ranged, suffix and unsatisfiable requests from the Rust-opened handle', async () => {
    const root = await scratch();
    const bytes = randomBytes(3 * MIB + 17);
    await writeFile(path.join(root, 'video.mp4'), bytes);
    const linked = await tryLink('video.mp4', path.join(root, 'link.mp4'));
    const { url, workers } = await server(root);

    const full = await get(url('video.mp4'));
    expect(full.status).toBe(200);
    expect(full.headers['content-length']).toBe(String(bytes.length));
    expect(sha256(full.body)).toBe(sha256(bytes));

    const middle = await get(url('video.mp4'), { Range: 'bytes=100-1048675' });
    expect(middle.status).toBe(206);
    expect(middle.headers['content-range']).toBe(`bytes 100-1048675/${bytes.length}`);
    expect(middle.body.equals(bytes.subarray(100, 1048676))).toBe(true);

    const suffix = await get(url('video.mp4'), { Range: 'bytes=-500' });
    expect(suffix.status).toBe(206);
    expect(suffix.body.equals(bytes.subarray(bytes.length - 500))).toBe(true);

    const open = await get(url('video.mp4'), { Range: `bytes=${bytes.length - 3}-` });
    expect(open.status).toBe(206);
    expect(open.body.equals(bytes.subarray(bytes.length - 3))).toBe(true);

    const beyond = await get(url('video.mp4'), { Range: `bytes=${bytes.length}-` });
    expect(beyond.status).toBe(416);
    expect(beyond.headers['content-range']).toBe(`bytes */${bytes.length}`);

    const missing = await get(url('missing.mp4'));
    expect(missing.status).toBe(404);

    const results = await Promise.all(workers.map((worker) => worker.settled));
    expect(results.slice(0, 4).map((r) => r.code)).toEqual([0, 0, 0, 0]);
    for (const result of results.slice(0, 5)) expect(result.stderr).toMatch(/input released\n$/);
    expect(results[5].code).toBe(1);
    expect(results[5].stderr).toMatch(/\[Missing\]/);

    if (linked) {
      const link = await get(url('link.mp4'));
      expect(link.status).toBe(404);
      const refused = await workers.at(-1).settled;
      expect(refused.stderr).toMatch(/is a symbolic link \[Link\]/);
    }
  }, 60_000);

  it('holds the native reader back while the client does not read, then completes', async () => {
    const root = await scratch();
    const bytes = randomBytes(64 * MIB);
    await writeFile(path.join(root, 'large.mp4'), bytes);
    const { url, workers } = await server(root);

    const received = [];
    let res;
    await new Promise((resolve, reject) => {
      http.get(url('large.mp4'), (response) => {
        res = response;
        response.once('data', (chunk) => {
          received.push(chunk);
          response.pause();
          resolve();
        });
      }).on('error', reject);
    });
    await delay(1000);
    const [{ child }] = workers;
    const pausedBytes = received.reduce((n, chunk) => n + chunk.length, 0) + res.readableLength;
    // The worker is alive, blocked writing into a full pipe, and holds only
    // its bounded buffer; the transfer has not run ahead of the client.
    expect(child.exitCode).toBeNull();
    expect(holds(child.pid, path.join(root, 'large.mp4'))).toBe(true);
    expect(pausedBytes).toBeLessThan(16 * MIB);
    expect(procStatus(child.pid, 'VmHWM')).toBeLessThan(48 * 1024);

    res.on('data', (chunk) => received.push(chunk));
    res.resume();
    await once(res, 'end');
    expect(sha256(Buffer.concat(received))).toBe(sha256(bytes));
    const result = await workers[0].settled;
    expect(result.code).toBe(0);
    expect(result.stderr).toMatch(`sent ${bytes.length} bytes from byte 0; input released`);
  }, 60_000);

  it('settles the native reader by itself when the client aborts mid-transfer', async () => {
    const root = await scratch();
    const bytes = randomBytes(64 * MIB);
    await writeFile(path.join(root, 'large.mp4'), bytes);
    const { url, workers } = await server(root);

    const request = http.get(url('large.mp4'), { headers: { Range: 'bytes=1000-' } });
    const [response] = await once(request, 'response');
    await once(response, 'data');
    const [{ child, settled }] = workers;
    expect(holds(child.pid, path.join(root, 'large.mp4'))).toBe(true);
    request.destroy();
    response.on('error', () => {});

    const result = await Promise.race([settled, delay(20_000).then(() => null)]);
    expect(result).not.toBeNull();
    // An ordinary exit, not a kill: the worker observed the broken pipe,
    // stopped reading and released the input before reporting.
    expect(result.signal).toBeNull();
    expect(result.code).toBe(1);
    expect(result.stderr).toMatch(
      new RegExp(`stopped after \\d+ of ${bytes.length - 1000} bytes: .*Broken pipe.*; input released\\n$`),
    );
  }, 60_000);

  it('settles the native reader by itself when the client leaves while it is opening', async () => {
    const root = await scratch();
    await writeFile(path.join(root, 'large.mp4'), randomBytes(64 * MIB));
    const { url, workers } = await server(root);

    const request = http.get(url('large.mp4'));
    request.on('error', () => {});
    while (!workers.length) await delay(1);
    request.destroy();

    const result = await Promise.race([workers[0].settled, delay(20_000).then(() => null)]);
    expect(result).not.toBeNull();
    expect(result.signal).toBeNull();
    // Usually no window was sent; if the header won the race, the transfer
    // began and ended at the broken pipe instead.
    expect(result.stderr).toMatch(/(no window sent \(""\)|Broken pipe.*); input released\n$/);
  }, 60_000);

  async function writeCbz(file, pages) {
    const zip = new yazl.ZipFile();
    for (const [name, bytes] of pages) zip.addBuffer(bytes, name);
    zip.end();
    const chunks = [];
    for await (const chunk of zip.outputStream) chunks.push(chunk);
    await writeFile(file, Buffer.concat(chunks));
    return Buffer.concat(chunks);
  }

  function decoderInput(root, name) {
    const child = spawn(WORKER, ['--qualify-decoder-input', root, name, process.execPath, ADAPTER], {
      stdio: ['ignore', 'pipe', 'pipe'],
    });
    const stdout = [];
    child.stdout.on('data', (chunk) => stdout.push(chunk));
    return settlement(child).then((result) => ({ ...result, stdout: Buffer.concat(stdout).toString('utf8') }));
  }

  it('feeds a Rust-opened CBZ to the existing ZIP validation as seekable codec input', async () => {
    const root = await scratch();
    const pages = [['001.png', randomBytes(300_000)], ['002.png', randomBytes(5)], ['sub/003.jpg', randomBytes(70_000)]];
    const archive = await writeCbz(path.join(root, 'comic.cbz'), pages);
    await writeFile(path.join(root, 'truncated.cbz'), archive.subarray(0, archive.length - 40));
    const linked = await tryLink('comic.cbz', path.join(root, 'link.cbz'));

    const ok = await decoderInput(root, 'comic.cbz');
    expect(ok.code).toBe(0);
    expect(ok.stderr).toMatch(/zip_verify completed; child reaped; input released\n$/);
    const { entries } = JSON.parse(ok.stdout);
    expect(entries.map((e) => [e.name, e.size])).toEqual(pages.map(([name, bytes]) => [name, bytes.length]));

    const corrupt = await decoderInput(root, 'truncated.cbz');
    expect(corrupt.code).toBe(1);
    expect(corrupt.stderr).toMatch(/codec zip_verify/);

    if (linked) {
      const refused = await decoderInput(root, 'link.cbz');
      expect(refused.code).toBe(1);
      expect(refused.stderr).toMatch(/is a symbolic link \[Link\]/);
    }
  }, 60_000);
});
