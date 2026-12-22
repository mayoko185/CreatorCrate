// Historical reference custody (MR-0A-Q3; docs/native/DEPLOYMENT.md,
// "Historical reference procedure"). Materializes one pinned, committed
// source revision into a new disposable directory under test-results/ and
// verifies it byte for byte against the Git objects, so that compatibility
// qualification runs genuine historical code and never the current tree.
//
//   node tests/native-qualification/historical-reference.mjs pins
//   node tests/native-qualification/historical-reference.mjs materialize <role> <directory>
//   node tests/native-qualification/historical-reference.mjs verify <role> <directory>
//
// Run from this repository (it reads only its Git objects: no checkout, no
// remote, no moving branch or tag). Blob bytes are written raw, without
// attribute or line-ending conversion. `verify` refuses a missing, extra,
// changed or symbolic-link entry, so run it again just before and after each
// use. This tool never executes the reference: run it only in an isolated
// runtime whose dependencies match the pinned lockfile. Node.js resolves
// packages upward from the reference, so on this host it would reach this
// repository's node_modules instead.
import crypto from 'node:crypto';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const repository = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');

// The runtime source a reference run needs. A role may add paths when a
// later qualification needs that revision's own build inputs.
const RUNTIME_PATHS = [
  'package.json', 'pnpm-lock.yaml', 'pnpm-workspace.yaml',
  'src', 'scripts', 'migrations', 'vendor/7zip-wasm', 'tests/native-qualification',
];

// The four reference drivers were first committed with the drivers pin and
// are absent from the outgoing application; the outgoing role adds exactly
// these blobs so that each driver resolves the outgoing modules beside it.
const DRIVERS = {
  'tests/native-qualification/authentication-reference.mjs': '3703a09157aae6908c2bbd3ebd9a5dfc9aa6300c',
  'tests/native-qualification/conversion-reference.mjs': '3af01cd1addd8843cc60969b7d1843c466d7eaca',
  'tests/native-qualification/initializer-reference.mjs': 'd3e812eca1a92f75b3ed4fb94c51860e052be4a7',
  'tests/native-qualification/security-reference.mjs': 'f51052e989bd8c445dca522a23d0cb033e6f92fe',
};

const PINS = {
  // Last commit before native-installation exclusion: its startup and
  // auth:reset reach the outgoing auth-state refusal (downgrade evidence).
  outgoing: {
    commit: '79ce9c59b4d614adefdf3353c822c82b690c162a',
    tree: '0d7d76b723147228fb299d5cab6def97e7180f2c',
    overlay: { commit: '90682ba24191047acfaa03439f0acd78f0a75277', blobs: DRIVERS },
    // The overlay is sound only while the two revisions share these objects.
    shared: ['src/db.js', 'migrations', 'pnpm-lock.yaml', 'package.json'],
  },
  drivers: {
    commit: '90682ba24191047acfaa03439f0acd78f0a75277',
    tree: '80e531a1e1d3a6fe0f0d151cc2daa01411d3f213',
  },
  'sqlite-recovery': {
    commit: '6a2709637d316b5918831f6d00847047ca759d6c',
    tree: '5d84867f1b16cd07b6c9a15bf082e5e1a7d225af',
    // Its probes hold only against its own worker and schema.
    paths: ['native'],
  },
  'dual-mode': {
    commit: '79069f6a7f9f4d3d720c73ee0b06b8ca96c390a9',
    tree: '9e14de02adcf071ea9dc2f047d13d3a6d1ceedbc',
  },
  versioning: {
    commit: '682f4de804b4adf5995ce21577e336b652db8754',
    tree: '017b97c963972231b0c136f55f8034c9f36bd294',
  },
};

class Refusal extends Error {}

function refuse(message) {
  throw new Refusal(message);
}

function git(args, input) {
  return execFileSync('git', ['-C', repository, ...args], {
    input, maxBuffer: 512 * 1024 * 1024, stdio: ['pipe', 'pipe', 'pipe'], windowsHide: true,
  });
}

function revParse(spec) {
  try {
    return git(['rev-parse', '--verify', '--quiet', spec]).toString().trim();
  } catch {
    return null;
  }
}

function blobId(bytes) {
  return crypto.createHash('sha1').update(`blob ${bytes.length}\0`).update(bytes).digest('hex');
}

function listTree(commit, paths) {
  const out = git(['ls-tree', '-r', '-z', '--full-tree', commit, '--', ...paths]).toString('utf8');
  return out.split('\0').filter(Boolean).map((line) => {
    const tab = line.indexOf('\t');
    const [mode, type, oid] = line.slice(0, tab).split(' ');
    return { mode, type, oid, path: line.slice(tab + 1) };
  });
}

function readBlobs(oids) {
  const out = git(['cat-file', '--batch'], `${oids.join('\n')}\n`);
  const blobs = new Map();
  let at = 0;
  for (const expected of oids) {
    const newline = out.indexOf(0x0a, at);
    const [oid, type, size] = out.subarray(at, newline).toString().split(' ');
    if (oid !== expected || type !== 'blob') refuse(`object ${expected} is not an available blob`);
    const start = newline + 1;
    const bytes = out.subarray(start, start + Number(size));
    if (blobId(bytes) !== oid) refuse(`object ${oid} does not hash to its name`);
    blobs.set(oid, bytes);
    at = start + Number(size) + 1;
  }
  return blobs;
}

// The exact expected content: every entry with its mode and blob identity.
function expectedEntries(role) {
  const pin = PINS[role];
  if (!pin) refuse(`unknown role "${role}" (known: ${Object.keys(PINS).join(', ')})`);
  if (revParse(`${pin.commit}^{commit}`) !== pin.commit) refuse(`commit ${pin.commit} is not available`);
  if (revParse(`${pin.commit}^{tree}`) !== pin.tree) refuse(`commit ${pin.commit} does not have tree ${pin.tree}`);
  const entries = listTree(pin.commit, [...RUNTIME_PATHS, ...(pin.paths ?? [])]);
  if (!entries.some((entry) => entry.path.startsWith('src/'))) refuse(`${role}: no src/ at ${pin.commit}`);
  if (pin.overlay) {
    const { commit, blobs } = pin.overlay;
    for (const shared of pin.shared) {
      const ours = revParse(`${pin.commit}:${shared}`);
      if (!ours || ours !== revParse(`${commit}:${shared}`)) refuse(`${role}: ${shared} differs from ${commit}`);
    }
    for (const [file, oid] of Object.entries(blobs)) {
      if (entries.some((entry) => entry.path === file)) refuse(`${role}: ${file} already exists at ${pin.commit}`);
      if (revParse(`${commit}:${file}`) !== oid) refuse(`${role}: ${file} at ${commit} is not ${oid}`);
      entries.push({ mode: '100644', type: 'blob', oid, path: file });
    }
  }
  for (const entry of entries) {
    if (entry.type !== 'blob' || (entry.mode !== '100644' && entry.mode !== '100755')) {
      refuse(`${role}: ${entry.path} is a ${entry.type} of mode ${entry.mode}; only regular files are supported`);
    }
  }
  return entries.sort((a, b) => (a.path < b.path ? -1 : a.path > b.path ? 1 : 0));
}

function manifestDigest(entries) {
  const lines = entries.map((entry) => `${entry.mode} ${entry.oid} ${entry.path}\n`).join('');
  return crypto.createHash('sha256').update(lines).digest('hex');
}

// Disposable references live only under this repository's ignored
// test-results/ directory, reached without symbolic links.
function containedDirectory(directory) {
  const results = fs.realpathSync(path.join(repository, 'test-results'));
  const target = path.resolve(directory);
  const parent = fs.realpathSync(path.dirname(target));
  const relative = path.relative(results, path.join(parent, path.basename(target)));
  if (relative === '' || relative.startsWith('..') || path.isAbsolute(relative)) {
    refuse(`${target} is not inside ${results}`);
  }
  return target;
}

function walk(root) {
  const found = new Map();
  const visit = (directory, prefix) => {
    for (const name of fs.readdirSync(directory)) {
      const full = path.join(directory, name);
      const relative = prefix ? `${prefix}/${name}` : name;
      const stats = fs.lstatSync(full);
      if (stats.isSymbolicLink()) refuse(`${relative} is a symbolic link`);
      if (stats.isDirectory()) visit(full, relative);
      else if (stats.isFile()) found.set(relative, stats);
      else refuse(`${relative} is not a regular file or directory`);
    }
  };
  visit(root, '');
  return found;
}

function verify(role, directory) {
  const entries = expectedEntries(role);
  const root = containedDirectory(directory);
  const stats = fs.lstatSync(root);
  if (!stats.isDirectory()) refuse(`${root} is not a directory`);
  const found = walk(root);
  const extra = [...found.keys()].filter((file) => !entries.some((entry) => entry.path === file));
  if (extra.length > 0) refuse(`${extra.length} unexpected file(s), first ${extra[0]}`);
  let bytes = 0;
  for (const entry of entries) {
    const file = found.get(entry.path);
    if (!file) refuse(`missing ${entry.path}`);
    const content = fs.readFileSync(path.join(root, ...entry.path.split('/')));
    if (blobId(content) !== entry.oid) refuse(`${entry.path} differs from blob ${entry.oid}`);
    if (process.platform !== 'win32' && ((file.mode & 0o111) !== 0) !== (entry.mode === '100755')) {
      refuse(`${entry.path} does not have mode ${entry.mode}`);
    }
    bytes += content.length;
  }
  return { role, commit: PINS[role].commit, tree: PINS[role].tree, files: entries.length, bytes, manifest: manifestDigest(entries) };
}

function materialize(role, directory) {
  const entries = expectedEntries(role);
  const root = containedDirectory(directory);
  if (fs.existsSync(root) && (!fs.lstatSync(root).isDirectory() || fs.readdirSync(root).length > 0)) {
    refuse(`${root} exists and is not an empty directory`);
  }
  const blobs = readBlobs([...new Set(entries.map((entry) => entry.oid))]);
  fs.mkdirSync(root, { recursive: true });
  for (const entry of entries) {
    const target = path.join(root, ...entry.path.split('/'));
    fs.mkdirSync(path.dirname(target), { recursive: true });
    fs.writeFileSync(target, blobs.get(entry.oid), { flag: 'wx', mode: entry.mode === '100755' ? 0o755 : 0o644 });
  }
  return verify(role, root);
}

const [command, role, directory] = process.argv.slice(2);
try {
  let result;
  if (command === 'pins' && role === undefined) {
    result = Object.fromEntries(Object.entries(PINS).map(([name, pin]) => [name, { commit: pin.commit, tree: pin.tree }]));
  } else if (command === 'materialize' && role && directory) {
    result = { materialized: materialize(role, directory) };
  } else if (command === 'verify' && role && directory) {
    result = { verified: verify(role, directory) };
  } else {
    console.error('usage: historical-reference.mjs pins | materialize <role> <directory> | verify <role> <directory>');
    process.exit(2);
  }
  console.log(JSON.stringify(result));
} catch (error) {
  if (!(error instanceof Refusal)) throw error;
  console.error(`refused: ${error.message}`);
  process.exit(1);
}
