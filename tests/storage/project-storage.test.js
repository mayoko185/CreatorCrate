import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { resolveProjectDir, verifyProjectDirOwnership } from '../../src/storage/project-storage.js';
import { StorageError } from '../../src/storage/path-manager.js';

// ─── Helpers ─────────────────────────────────────────────────────────────

/**
 * Attempt to create a directory symlink; returns true if the platform supports it.
 * On Windows this requires Developer Mode or elevated privileges.
 */
function symlinksSupported() {
  try {
    const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'cc-symlink-test-'));
    const target = path.join(tmp, 'target');
    const link = path.join(tmp, 'link');
    fs.mkdirSync(target);
    // Windows: 'junction' works without elevation in most environments
    fs.symlinkSync(target, link, 'junction');
    fs.rmSync(tmp, { recursive: true, force: true });
    return true;
  } catch {
    return false;
  }
}

// ─── resolveProjectDir ───────────────────────────────────────────────────

describe('resolveProjectDir', () => {
  let tmpDir;
  let projectsRoot;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'cc-resolve-'));
    projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(projectsRoot, { recursive: true });
  });

  afterEach(() => {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('rejects an empty path', () => {
    expect(() => resolveProjectDir(projectsRoot, '')).toThrow(StorageError);
  });

  it('rejects an absolute relPath', () => {
    expect(() => resolveProjectDir(projectsRoot, '/etc/passwd')).toThrow(StorageError);
  });

  it('rejects traversal outside PROJECTS_ROOT', () => {
    expect(() => resolveProjectDir(projectsRoot, '..')).toThrow(StorageError);
    expect(() => resolveProjectDir(projectsRoot, '../../etc')).toThrow(StorageError);
  });

  it('rejects a path that resolves to PROJECTS_ROOT itself', () => {
    expect(() => resolveProjectDir(projectsRoot, '.')).toThrow(StorageError);
  });

  it('resolves a project directory name to a direct child of PROJECTS_ROOT', () => {
    const rel = '000042-my-project';
    const resolved = resolveProjectDir(projectsRoot, rel);
    expect(resolved).toBe(path.resolve(projectsRoot, rel));
    expect(path.dirname(resolved)).toBe(path.resolve(projectsRoot));
  });

  it('rejects an absolute path even when it is inside PROJECTS_ROOT', () => {
    const inside = path.join(projectsRoot, '000001-test');
    expect(() => resolveProjectDir(projectsRoot, inside)).toThrow(StorageError);
  });

  it('rejects a status-nested project path (old hierarchy is not valid)', () => {
    expect(() => resolveProjectDir(projectsRoot, 'active/000001-test')).toThrow(StorageError);
    expect(() => resolveProjectDir(projectsRoot, path.join('active', '000001-test')))
      .toThrow(StorageError);
  });

  describe('symlink rejection', () => {
    const hasSymlinks = symlinksSupported();

    it('refuses a project directory that is a symlink', () => {
      if (!hasSymlinks) return;

      const realDir = path.join(projectsRoot, 'real-target');
      fs.mkdirSync(realDir, { recursive: true });

      const linkDir = path.join(projectsRoot, '000001-link');
      fs.symlinkSync(realDir, linkDir, 'junction');

      expect(() => resolveProjectDir(projectsRoot, '000001-link')).toThrow(StorageError);
    });

    it('accepts a real directory that coexists with a symlink sibling', () => {
      if (!hasSymlinks) return;

      // Create a real directory alongside a symlink — only the target's
      // own path components are checked, not siblings.
      const realDir = path.join(projectsRoot, '000001-real');
      fs.mkdirSync(realDir, { recursive: true });

      const linkTarget = path.join(projectsRoot, 'link-target');
      fs.mkdirSync(linkTarget);
      const linkDir = path.join(projectsRoot, 'evil-link');
      fs.symlinkSync(linkTarget, linkDir, 'junction');

      expect(() => resolveProjectDir(projectsRoot, '000001-real')).not.toThrow();
    });
  });
});

// ─── verifyProjectDirOwnership ───────────────────────────────────────────

describe('verifyProjectDirOwnership', () => {
  it('returns true for matching ID with zero-padded prefix', () => {
    expect(verifyProjectDirOwnership('/root/active/000042-my-project', 42)).toBe(true);
  });

  it('returns true for long IDs (no truncation)', () => {
    expect(verifyProjectDirOwnership('/root/active/1234567-my-project', 1234567)).toBe(true);
  });

  it('returns false for wrong ID', () => {
    expect(verifyProjectDirOwnership('/root/active/000042-my-project', 43)).toBe(false);
  });

  it('returns false for ID 0 when directory has non-zero ID', () => {
    expect(verifyProjectDirOwnership('/root/active/000001-something', 0)).toBe(false);
  });

  it('returns false for a directory named with a different pattern', () => {
    expect(verifyProjectDirOwnership('/root/active/not-an-id-dir', 1)).toBe(false);
  });

  it('handles project dir in nested path correctly', () => {
    // The function uses basename, so the full path depth doesn't matter
    expect(verifyProjectDirOwnership('/a/b/c/000007-test', 7)).toBe(true);
  });
});
