// Workspace sampling used by the native qualification entry point. The worker
// removes workspaces while they are sampled, so only disappearance (ENOENT) of
// a nested entry may be skipped; every other error must fail the sample rather
// than understate it. Faults are injected through node:fs so that real
// directories supply everything else.
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const faults = vi.hoisted(() => ({ stat: new Map(), readdir: new Map() }));

vi.mock('node:fs', async (importOriginal) => {
  const fs = await importOriginal();
  const inject = (map, name, real) => (target, ...args) => {
    const code = map.get(path.resolve(String(target)));
    if (code) throw Object.assign(new Error(`${code}: injected ${name} '${target}'`), { code });
    return real(target, ...args);
  };
  const statSync = inject(faults.stat, 'stat', fs.statSync);
  const readdirSync = inject(faults.readdir, 'scandir', fs.readdirSync);
  return { ...fs, default: { ...fs, statSync, readdirSync }, statSync, readdirSync };
});

const { treeBytes } = await import('../src/native/qualify-worker.js');

let root;
beforeEach(() => {
  root = mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-tree-bytes-'));
  mkdirSync(path.join(root, 'ws-1', 'stage'), { recursive: true });
  writeFileSync(path.join(root, 'top.bin'), Buffer.alloc(100));
  writeFileSync(path.join(root, 'ws-1', 'a.bin'), Buffer.alloc(1000));
  writeFileSync(path.join(root, 'ws-1', 'stage', 'b.bin'), Buffer.alloc(10_000));
});
afterEach(() => {
  faults.stat.clear();
  faults.readdir.clear();
  rmSync(root, { recursive: true, force: true });
});

const at = (...parts) => path.resolve(root, ...parts);

describe('treeBytes', () => {
  it('counts every regular file in the tree', () => {
    expect(treeBytes(root)).toBe(11_100);
  });

  it('skips a file that disappears between listing and stat (ENOENT)', () => {
    faults.stat.set(at('ws-1', 'a.bin'), 'ENOENT');
    expect(treeBytes(root)).toBe(10_100);
  });

  it.each(['EACCES', 'EIO'])('propagates a file-level %s instead of understating the sample', (code) => {
    faults.stat.set(at('ws-1', 'stage', 'b.bin'), code);
    expect(() => treeBytes(root)).toThrow(expect.objectContaining({ code }));
  });

  it('skips a nested directory that disappears and still counts the surviving files', () => {
    faults.readdir.set(at('ws-1', 'stage'), 'ENOENT');
    expect(treeBytes(root)).toBe(1_100);
    rmSync(at('ws-1'), { recursive: true });
    expect(treeBytes(root)).toBe(100);
  });

  it.each(['EACCES', 'EIO'])('propagates a nested directory traversal %s', (code) => {
    faults.readdir.set(at('ws-1'), code);
    expect(() => treeBytes(root)).toThrow(expect.objectContaining({ code }));
  });

  it.each(['ENOENT', 'EACCES', 'EIO'])('never produces a sample when the root itself fails (%s)', (code) => {
    faults.readdir.set(path.resolve(root), code);
    expect(() => treeBytes(root)).toThrow(expect.objectContaining({ code }));
  });

  it('fails for a missing root', () => {
    expect(() => treeBytes(at('missing'))).toThrow(expect.objectContaining({ code: 'ENOENT' }));
  });
});
