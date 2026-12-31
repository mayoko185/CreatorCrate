import fs from 'node:fs';
import path from 'node:path';
import {
  createProjectDirectoryOwnershipRepository,
  createProjectOwnershipMarker,
  generateProjectOwnershipToken,
  PROJECT_OWNERSHIP_MARKER_FILENAME,
} from './project-records.js';

/**
 * Bind a fixture project created directly through the project repository the
 * way real project creation does: a pending SQLite token, the on-disk marker,
 * then `bound`. Returns the token.
 */
export function bindTestProjectOwnership(db, projectId, absPath) {
  const repository = createProjectDirectoryOwnershipRepository(db);
  const token = generateProjectOwnershipToken();
  repository.createPending(projectId, token);
  createProjectOwnershipMarker(absPath, token);
  repository.markBound(projectId, token);
  return token;
}

/**
 * Put project B's directory (with B's marker) at project A's stored pathname,
 * keeping A's original directory aside so the test can restore it. This is
 * the whole-root substitution PM-1B must refuse.
 */
export function substituteProjectRoot(aAbsPath, bAbsPath) {
  const aside = `${aAbsPath}.aside`;
  fs.renameSync(aAbsPath, aside);
  fs.cpSync(bAbsPath, aAbsPath, { recursive: true });
  return {
    aside,
    restore() {
      fs.rmSync(aAbsPath, { recursive: true, force: true });
      fs.renameSync(aside, aAbsPath);
    },
  };
}

/** Snapshot every file under `dir` as relative path → bytes (hex). */
export function snapshotTree(dir) {
  const out = {};
  const walk = (current, rel) => {
    for (const entry of fs.readdirSync(current, { withFileTypes: true })) {
      const childRel = rel ? `${rel}/${entry.name}` : entry.name;
      const childAbs = path.join(current, entry.name);
      if (entry.isDirectory()) walk(childAbs, childRel);
      else out[childRel] = fs.readFileSync(childAbs).toString('hex');
    }
  };
  walk(dir, '');
  return out;
}

/**
 * Count real ownership-marker opens made through `fs.openSync` while `fn`
 * runs. Uses a spy on the shared `node:fs` default export, which the marker
 * reader calls, so this counts actual file opens rather than verifier calls.
 */
export async function countMarkerOpens(vi, fn) {
  const spy = vi.spyOn(fs, 'openSync');
  try {
    await fn();
    return spy.mock.calls.filter(([target]) => (
      typeof target === 'string' && path.basename(target) === PROJECT_OWNERSHIP_MARKER_FILENAME
    )).length;
  } finally {
    spy.mockRestore();
  }
}

/**
 * What CreatorCrate Core's adoption of older projects recorded of them, as a
 * test sets and reads it (persistence/ownership.rs).
 */
export function adoptionRecords(db) {
  const KEY = 'project_ownership.adoption.v1';
  const put = db.prepare('INSERT INTO app_meta (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value');
  const updatedAt = '2026-01-01T00:00:00.000Z';
  const noteKey = (projectId) => `${KEY}.project.${projectId}`;
  return {
    /** Its one pass has looked at every project there is. */
    complete() {
      const upperBound = db.prepare('SELECT COALESCE(MAX(id), 0) FROM projects').pluck().get();
      const counts = { bound: 0, adopted: 0, completed: 0, notRequired: 0, retryable: 0, recoveryRequired: 0 };
      put.run(KEY, JSON.stringify({ version: 1, phase: 'completed', cursor: upperBound, upperBound, counts, updatedAt }));
    },
    /** It left the project unresolved. */
    note(projectId, { status = 'recovery-required', reason = 'manifest-missing' } = {}) {
      put.run(noteKey(projectId), JSON.stringify({ version: 1, status, reason, updatedAt }));
    },
    forget: (projectId) => db.prepare('DELETE FROM app_meta WHERE key = ?').run(noteKey(projectId)),
    /** `{ status, reason }` of an unresolved project, or null. */
    noted(projectId) {
      const stored = db.prepare('SELECT value FROM app_meta WHERE key = ?').pluck().get(noteKey(projectId));
      if (stored === undefined) return null;
      const { status, reason } = JSON.parse(stored);
      return { status, reason };
    },
  };
}
