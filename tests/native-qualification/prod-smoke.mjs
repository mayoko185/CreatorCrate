// Disposable production smoke, run by prod-smoke.sh inside the disposable
// production container (docker exec, as the creatorcrate runtime user)
// against the default Rust-led server on localhost:3000. Uses disposable data
// only.
// Ends with "PROD-SMOKE RESULT PASS|FAIL"; exit status 0 only if every check
// passed.
import { createRequire } from 'node:module';
import {
  closeSync, constants, fstatSync, lstatSync, mkdirSync, openSync, readdirSync, readFileSync, realpathSync, statSync,
} from 'node:fs';
import path from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { pathToFileURL } from 'node:url';

const BASE = 'http://127.0.0.1:3000';
const PROJECTS = process.env.PROJECTS_ROOT;
const checks = [];
function check(name, ok, detail = '') {
  checks.push(ok);
  console.log(`[${ok ? 'PASS' : 'FAIL'}] ${name}${detail ? `: ${detail}` : ''}`);
  if (!ok) throw new Error(`${name} failed`);
}

// The disposable fixture's sources and the Watermark outputs the existing
// renderer publishes for them in the `final` category (patreon mode, PNG).
export const SOURCES = ['page-01.png', 'page-02.png', 'page-03.png'];
export const OUTPUT_DIR = 'final';
export const EXPECTED_WATERMARK_OUTPUTS = SOURCES.map((name) => `${OUTPUT_DIR}/${name.replace(/\.png$/, '_wm.png')}`);

// The output directory must be the project's own real directory directly
// under the project root: a symbolic link (or a root that resolves elsewhere)
// would let every file check pass on files outside the project. Before the
// Apply the directory may not exist yet (`allowMissing`).
function outputDirectoryProblems(root, { allowMissing }) {
  let realRoot;
  try {
    if (!lstatSync(root).isDirectory()) return [`project root ${root} is not a real directory`];
    realRoot = realpathSync(root);
  } catch (err) {
    return [`project root ${root} unavailable (${err.code})`];
  }
  if (realRoot !== path.resolve(root)) return [`project root ${root} resolves to ${realRoot}`];
  const dir = path.join(root, OUTPUT_DIR);
  let stat;
  try {
    stat = lstatSync(dir);
  } catch (err) {
    return err.code === 'ENOENT' && allowMissing ? [] : [`${OUTPUT_DIR}/ unavailable (${err.code})`];
  }
  if (stat.isSymbolicLink()) return [`${OUTPUT_DIR}/ is a symbolic link`];
  if (!stat.isDirectory()) return [`${OUTPUT_DIR}/ is not a directory`];
  const realDir = realpathSync(dir);
  return realDir === path.join(realRoot, OUTPUT_DIR) ? [] : [`${OUTPUT_DIR}/ resolves to ${realDir}`];
}

// Before the Apply: the output directory is absent or the project's own, and
// no expected output path exists in any form, so nothing pre-existing can
// satisfy the checks after the Apply.
export function watermarkPreApplyProblems(root) {
  const problems = outputDirectoryProblems(root, { allowMissing: true });
  if (problems.length > 0) return problems;
  for (const rel of EXPECTED_WATERMARK_OUTPUTS) {
    try {
      lstatSync(path.join(root, rel));
      problems.push(`${rel} already exists`);
    } catch (err) {
      if (err.code !== 'ENOENT') problems.push(`${rel} could not be checked (${err.code})`);
    }
  }
  return problems;
}

// After the Apply: the job reported exactly the expected paths, the output
// directory is still the project's own, and each output is a nonempty
// regular file (not a symbolic link).
export function watermarkOutputProblems(root, generatedPaths) {
  const problems = [];
  const reported = [...(generatedPaths ?? [])].sort();
  if (JSON.stringify(reported) !== JSON.stringify([...EXPECTED_WATERMARK_OUTPUTS].sort())) {
    problems.push(`job reported ${JSON.stringify(reported)}, expected ${JSON.stringify(EXPECTED_WATERMARK_OUTPUTS)}`);
  }
  const directoryProblems = outputDirectoryProblems(root, { allowMissing: false });
  if (directoryProblems.length > 0) return [...problems, ...directoryProblems];
  for (const rel of EXPECTED_WATERMARK_OUTPUTS) {
    let stat;
    try {
      stat = lstatSync(path.join(root, rel));
    } catch (err) {
      problems.push(`${rel} missing (${err.code})`);
      continue;
    }
    if (stat.isSymbolicLink()) problems.push(`${rel} is a symbolic link`);
    else if (!stat.isFile()) problems.push(`${rel} is not a regular file`);
    else if (stat.size === 0) problems.push(`${rel} is empty`);
  }
  return problems;
}

// Reads one output without following a symbolic link and decodes every
// pixel. Metadata alone is not enough: a PNG truncated after its header
// reports a valid format and size but cannot be decoded.
export async function decodePng(file, sharp) {
  const fd = openSync(file, constants.O_RDONLY | (constants.O_NOFOLLOW ?? 0));
  let bytes;
  try {
    if (!fstatSync(fd).isFile()) throw new Error('not a regular file');
    bytes = readFileSync(fd);
  } finally {
    closeSync(fd);
  }
  const meta = await sharp(bytes).metadata();
  if (meta.format !== 'png') throw new Error(`format ${meta.format}, not png`);
  const { data, info } = await sharp(bytes, { failOn: 'warning' }).raw().toBuffer({ resolveWithObject: true });
  if (info.width !== meta.width || info.height !== meta.height || data.length === 0
    || info.width * info.height * info.channels !== data.length) {
    throw new Error(`decoded ${data.length} bytes as ${info.width}x${info.height}x${info.channels}, header ${meta.width}x${meta.height}`);
  }
  return { width: info.width, height: info.height, channels: info.channels, size: bytes.length };
}

export async function checkWatermarkOutputs(root, generatedPaths, sharp) {
  const problems = watermarkOutputProblems(root, generatedPaths);
  check('Watermark outputs published as expected', problems.length === 0,
    problems.length ? problems.join('; ') : EXPECTED_WATERMARK_OUTPUTS.join(', '));
  for (const rel of EXPECTED_WATERMARK_OUTPUTS) {
    let decoded;
    try {
      decoded = await decodePng(path.join(root, rel), sharp);
    } catch (err) {
      check(`${rel} fully decodes as PNG`, false, err.message);
    }
    check(`${rel} fully decodes as PNG`, true, `${decoded.width}x${decoded.height}, ${decoded.channels} channels, ${decoded.size} bytes`);
  }
}

// Runs a smoke body and returns its verdict; any failed check or error makes
// it FAIL.
export async function runSmoke(body) {
  checks.length = 0;
  try {
    await body();
    return { pass: true, line: `PROD-SMOKE RESULT PASS (${checks.length} checks)` };
  } catch (err) {
    return { pass: false, line: `PROD-SMOKE RESULT FAIL: ${err.stack ?? err}` };
  }
}

let cookie = '';
let csrf = '';
async function http(method, url, { json, form, accept = 'application/json' } = {}) {
  const headers = { accept, cookie };
  let body;
  if (json !== undefined) { headers['content-type'] = 'application/json'; body = JSON.stringify(json); }
  if (form !== undefined) { headers['content-type'] = 'application/x-www-form-urlencoded'; body = new URLSearchParams(form).toString(); }
  if (method !== 'GET') headers['x-csrf-token'] = csrf;
  const res = await fetch(BASE + url, { method, headers, body, redirect: 'manual' });
  for (const c of res.headers.getSetCookie()) {
    const pair = c.split(';')[0];
    const name = pair.split('=')[0];
    cookie = [...cookie.split('; ').filter((p) => p && !p.startsWith(`${name}=`)), pair].join('; ');
  }
  const text = await res.text();
  let data = text;
  try { data = JSON.parse(text); } catch { /* not JSON */ }
  return { status: res.status, data, headers: res.headers };
}

async function pollJob(jobId, label) {
  const deadline = Date.now() + 180_000;
  const seen = new Set();
  for (;;) {
    const { status, data } = await http('GET', `/processing/jobs/${jobId}`);
    if (status !== 200) throw new Error(`${label} poll ${status}: ${JSON.stringify(data)}`);
    const state = data.job.status ?? data.job.state;
    seen.add(state);
    if (['succeeded', 'completed', 'failed', 'cancelled', 'canceled', 'error'].includes(state)) {
      return { job: data.job, seen: [...seen] };
    }
    if (Date.now() > deadline) throw new Error(`${label} job never finished: ${JSON.stringify(data.job)}`);
    await delay(250);
  }
}

// Root-relative paths of every file under `root`.
function files(root, dir = root) {
  const out = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) out.push(...files(root, full));
    else out.push(path.relative(root, full).replaceAll('\\', '/'));
  }
  return out;
}

// A process's command line, parent and user; null once it has exited.
function processFacts(pid) {
  try {
    const status = readFileSync(`/proc/${pid}/status`, 'utf8');
    return {
      args: readFileSync(`/proc/${pid}/cmdline`, 'utf8').split('\0'),
      parent: Number(/^PPid:\s*(\d+)/m.exec(status)[1]),
      uid: Number(/^Uid:\s*(\d+)/m.exec(status)[1]),
    };
  } catch (err) {
    if (err.code === 'ENOENT' || err.code === 'ESRCH') return null;
    throw err;
  }
}

async function main() {
  const sharp = createRequire('/app/package.json')('sharp');
  const core = processFacts(1);
  check('CreatorCrate Core is the main process', core.args[0] === '/app/native/bin/creatorcrate-native-worker' && core.args[1] === '--serve',
    core.args.slice(0, 2).join(' '));
  const web = readdirSync('/proc').filter((name) => /^[0-9]+$/.test(name)).map(processFacts)
    .filter((entry) => entry?.args[1] === '/app/src/server.js');
  check('Core launched the one web process', web.length === 1 && web[0].parent === 1, `parents [${web.map((entry) => entry.parent).join(', ')}]`);
  check('both run as the runtime user', [core, ...web].every((entry) => entry.uid === process.getuid() && entry.uid !== 0), `uid ${process.getuid()}`);

  const health = await http('GET', '/health');
  check('GET /health', health.status === 200 && health.data.status === 'ok' && health.data.database === 'ok', JSON.stringify(health.data));

  const home = await http('GET', '/', { accept: 'text/html' });
  csrf = /name="_csrf" value="([^"]+)"/.exec(home.data)?.[1] ?? '';
  check('GET / renders with a CSRF token', home.status === 200 && csrf.length > 0, `status ${home.status}`);

  // Project, with the catalogue defaults; retried with the first listed value if no default exists.
  const fields = { title: 'Qualification Smoke', description: '', notes: '', status: '', projectType: '', _csrf: csrf };
  let created = await http('POST', '/projects', { form: fields });
  if (created.status === 422) {
    for (const key of ['status', 'projectType']) {
      const listed = /one of: ([^,.]+)/.exec(created.data.errors?.[key] ?? '')?.[1];
      if (listed) fields[key] = listed.trim();
    }
    created = await http('POST', '/projects', { form: fields });
  }
  check('create a disposable project', created.status === 201, JSON.stringify(created.data));
  const projectId = created.data.project.id;
  const projectDir = readdirSync(PROJECTS).find((name) => name.startsWith(String(projectId).padStart(6, '0') + '-'));
  check('project directory created', Boolean(projectDir), projectDir);
  const root = path.join(PROJECTS, projectDir);
  const colors = ['#c0392b', '#2980b9', '#27ae60'];
  for (const [index, name] of SOURCES.entries()) {
    await sharp({ create: { width: 1200, height: 1600, channels: 3, background: colors[index] } }).png().toFile(path.join(root, name));
  }
  mkdirSync(path.join(PROJECTS, 'watermarks'), { recursive: true });
  await sharp({ create: { width: 300, height: 120, channels: 4, background: { r: 255, g: 255, b: 255, alpha: 0.6 } } })
    .png().toFile(path.join(PROJECTS, 'watermarks', 'smoke-mark.png'));

  const scan = await http('POST', `/projects/${projectId}/scan`, { form: { _csrf: csrf } });
  check('scan the project', [200, 202, 302, 303].includes(scan.status), `status ${scan.status} ${typeof scan.data === 'string' ? '' : JSON.stringify(scan.data).slice(0, 300)}`);
  const wmScan = await http('POST', '/processing/watermarks/scan', { json: {} });
  const wmList = await http('GET', '/processing/watermarks');
  const watermarks = wmList.data.watermarks ?? wmList.data.items ?? wmList.data;
  const watermarkId = Array.isArray(watermarks) ? watermarks[0]?.id : undefined;
  check('register the disposable watermark', wmScan.status === 200 && Number.isInteger(watermarkId), JSON.stringify(wmList.data).slice(0, 300));

  // Archive Preview, Apply and job polling.
  const archiveBody = { scope: { type: 'project' }, options: { archives: [{ archiveFormat: 'zip', imageFormat: 'jpeg', setName: 'Smoke' }] } };
  const archivePlan = await http('POST', `/projects/${projectId}/assets/processing/archive/plan`, { json: archiveBody });
  console.log(`  archive plan: ${JSON.stringify(archivePlan.data).slice(0, 600)}`);
  check('Archive Preview', archivePlan.status === 200 && archivePlan.data.plan?.executionSupported === true
    && (archivePlan.data.plan.operationBlockers ?? []).length === 0, `status ${archivePlan.status}`);
  const archiveApply = await http('POST', `/projects/${projectId}/assets/processing/archive/apply`,
    { json: { ...archiveBody, options: archivePlan.data.plan.options } });
  check('Archive Apply accepted', archiveApply.status === 202 && typeof archiveApply.data.jobId === 'string', JSON.stringify(archiveApply.data));
  const archiveJob = await pollJob(archiveApply.data.jobId, 'archive');
  console.log(`  archive job: ${JSON.stringify(archiveJob.job).slice(0, 600)}`);
  check('Archive job succeeded through polling', ['succeeded', 'completed'].includes(archiveJob.job.status ?? archiveJob.job.state), `states seen ${archiveJob.seen.join(' > ')}`);
  const zips = files(root).filter((f) => f.endsWith('.zip'));
  check('Archive output published by Core', zips.length === 1 && statSync(path.join(root, zips[0])).size > 0, zips.join(', '));

  // Watermark Preview (plan and preview image), Apply and job polling.
  const watermarkBody = { scope: { type: 'project' }, options: { mode: 'patreon', outputFormat: 'png', deleteSource: false, watermarkId, outputCategorySlug: 'final' } };
  const watermarkPlan = await http('POST', `/projects/${projectId}/assets/processing/watermark/plan`, { json: watermarkBody });
  console.log(`  watermark plan: ${JSON.stringify(watermarkPlan.data).slice(0, 800)}`);
  check('Watermark Preview (plan)', watermarkPlan.status === 200 && watermarkPlan.data.plan?.executionSupported !== false
    && (watermarkPlan.data.plan?.operationBlockers ?? []).length === 0, `status ${watermarkPlan.status}`);
  const previewImage = await fetch(`${BASE}/projects/${projectId}/assets/processing/watermark/preview-image`, {
    method: 'POST', headers: { 'content-type': 'application/json', cookie, 'x-csrf-token': csrf }, body: JSON.stringify(watermarkBody),
  });
  const previewBytes = Buffer.from(await previewImage.arrayBuffer());
  check('Watermark Preview image rendered', previewImage.status === 200 && previewBytes.length > 0,
    `${previewImage.status} ${previewImage.headers.get('content-type')} ${previewBytes.length} bytes`);
  const preApplyProblems = watermarkPreApplyProblems(root);
  check("Watermark output directory is the project's own and no output exists before the Apply", preApplyProblems.length === 0,
    preApplyProblems.length ? preApplyProblems.join('; ') : files(root).join(', '));
  const watermarkApply = await http('POST', `/projects/${projectId}/assets/processing/watermark/apply`,
    { json: { ...watermarkBody, options: watermarkPlan.data.plan?.options ?? watermarkBody.options } });
  check('Watermark Apply accepted', watermarkApply.status === 202 && typeof watermarkApply.data.jobId === 'string', JSON.stringify(watermarkApply.data));
  const watermarkJob = await pollJob(watermarkApply.data.jobId, 'watermark');
  console.log(`  watermark job: ${JSON.stringify(watermarkJob.job).slice(0, 600)}`);
  check('Watermark job succeeded through polling', ['succeeded', 'completed'].includes(watermarkJob.job.status ?? watermarkJob.job.state), `states seen ${watermarkJob.seen.join(' > ')}`);
  console.log(`  project files after processing: ${files(root).join(', ')}`);
  const artifacts = await http('GET', `/processing/jobs/${watermarkApply.data.jobId}/report?section=artifacts`);
  await checkWatermarkOutputs(root, artifacts.data.report?.items?.map((item) => item.path), sharp);

  const after = await http('GET', '/health');
  check('GET /health after processing', after.status === 200 && after.data.status === 'ok', JSON.stringify(after.data));
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const { pass, line } = await runSmoke(main);
  console.log(line);
  if (!pass) process.exitCode = 1;
}
