/**
 * Project-directory ownership marker primitives.
 *
 * The marker is a tiny CreatorCrate-internal file that witnesses which
 * logical project a directory belongs to. It carries only a format version
 * and the opaque ownership token also persisted in SQLite
 * (`project_directory_ownership`). It holds no business metadata.
 *
 * On-disk format (version 1), exactly 86 bytes of ASCII:
 *
 *     creatorcrate-owner/1 <token>\n
 *
 * where <token> is 64 lowercase hex characters, separated from the version
 * by one space and followed by one LF. Nothing else is accepted: no BOM, no
 * CR, no extra whitespace, lines, or fields.
 *
 * The marker represents logical ownership, not physical directory identity.
 * It travels with the project tree, so a moved (or marker-preserving copied)
 * directory still carries the same token. No inode/file-ID is recorded.
 *
 * Nothing here decides policy: callers compare results against SQLite and
 * decide what to do. Nothing here writes a marker: CreatorCrate Core alone
 * creates one, with its project, for an older project or as an operator asks
 * for it (native/creatorcrate-native/src/projects.rs and ownership/), in this
 * same format.
 */
import fs from 'node:fs';
import path from 'node:path';

export const PROJECT_OWNERSHIP_MARKER_FILENAME = '.creatorcrate-owner';
export const PROJECT_OWNERSHIP_MARKER_VERSION = 1;

const TOKEN_RE = /^[0-9a-f]{64}$/;
const MARKER_PREFIX = `creatorcrate-owner/${PROJECT_OWNERSHIP_MARKER_VERSION} `;
const MARKER_RE = /^creatorcrate-owner\/1 ([0-9a-f]{64})\n$/;

/** Exact size of a valid version-1 marker. */
export const PROJECT_OWNERSHIP_MARKER_SIZE = MARKER_PREFIX.length + 64 + 1;
/** Larger files are rejected without being fully read. */
export const PROJECT_OWNERSHIP_MARKER_MAX_BYTES = 256;

const O_NOFOLLOW = fs.constants.O_NOFOLLOW ?? 0;

export class ProjectOwnershipMarkerError extends Error {
  constructor(message, { code, cause } = {}) {
    super(message, cause ? { cause } : undefined);
    this.name = 'ProjectOwnershipMarkerError';
    this.code = code;
  }
}

// ─── Token ──────────────────────────────────────────────────────────────

/** @returns {boolean} whether `value` is a well-formed ownership token */
export function isValidProjectOwnershipToken(value) {
  return typeof value === 'string' && TOKEN_RE.test(value);
}

function requireToken(value) {
  if (!isValidProjectOwnershipToken(value)) {
    throw new ProjectOwnershipMarkerError('Ownership token is invalid.', { code: 'INVALID_TOKEN' });
  }
  return value;
}

// ─── Format ─────────────────────────────────────────────────────────────

/**
 * Strictly parse marker bytes.
 * @param {Buffer} buffer
 * @returns {string|null} the token, or null when the bytes are not exactly
 *   one valid version-1 marker
 */
export function parseProjectOwnershipMarker(buffer) {
  if (!Buffer.isBuffer(buffer) || buffer.length !== PROJECT_OWNERSHIP_MARKER_SIZE) return null;
  let text;
  try {
    text = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(buffer);
  } catch {
    return null;
  }
  const match = MARKER_RE.exec(text);
  return match ? match[1] : null;
}

// ─── Paths ──────────────────────────────────────────────────────────────

/**
 * The marker is always a direct child of the project directory. Callers pass
 * a project directory already resolved by the project-path safety checks;
 * the marker location itself is never caller-supplied.
 */
export function projectOwnershipMarkerPath(projectDir) {
  if (typeof projectDir !== 'string' || !path.isAbsolute(projectDir)) {
    throw new ProjectOwnershipMarkerError('Project directory must be an absolute path.', {
      code: 'INVALID_PROJECT_DIRECTORY',
    });
  }
  return path.join(path.resolve(projectDir), PROJECT_OWNERSHIP_MARKER_FILENAME);
}

function sameObject(a, b) {
  return a.dev === b.dev && a.ino === b.ino;
}

// A marker inside a symlinked or non-directory "project directory" is not
// inside the validated project directory.
function inspectProjectDir(projectDir) {
  let stats;
  try {
    stats = fs.lstatSync(projectDir, { bigint: true });
  } catch (err) {
    if (err.code === 'ENOENT' || err.code === 'ENOTDIR') return { status: 'unsafe', reason: 'project-directory-missing' };
    return { status: 'unreadable', code: err.code ?? null };
  }
  if (stats.isSymbolicLink() || !stats.isDirectory()) {
    return { status: 'unsafe', reason: 'project-directory-not-directory' };
  }
  return null;
}

// ─── Read / verify ──────────────────────────────────────────────────────

/**
 * Safely read the ownership marker of an already validated project directory.
 *
 * Result classes:
 * - `{ status: 'valid', token }` — a regular file containing exactly one
 *   version-1 marker.
 * - `{ status: 'missing' }` — no marker entry exists.
 * - `{ status: 'malformed', reason }` — a regular file whose content is not
 *   a valid marker (`'oversized'`, `'invalid-format'`).
 * - `{ status: 'unsafe', reason }` — the marker (or project directory) is a
 *   symlink, directory, or other non-regular entry, or changed while it was
 *   being read.
 * - `{ status: 'unreadable', code }` — an I/O or permission failure. This is
 *   uncertainty, never evidence of a mismatch.
 *
 * Never throws for filesystem conditions; throws only for an invalid
 * `projectDir` argument.
 */
export function readProjectOwnershipMarker(projectDir) {
  const markerPath = projectOwnershipMarkerPath(projectDir);
  const dirProblem = inspectProjectDir(path.dirname(markerPath));
  if (dirProblem) return dirProblem;

  let before;
  try {
    before = fs.lstatSync(markerPath, { bigint: true });
  } catch (err) {
    if (err.code === 'ENOENT') return { status: 'missing' };
    return { status: 'unreadable', code: err.code ?? null };
  }
  if (before.isSymbolicLink()) return { status: 'unsafe', reason: 'symlink' };
  if (!before.isFile()) return { status: 'unsafe', reason: 'not-regular-file' };
  if (before.size > BigInt(PROJECT_OWNERSHIP_MARKER_MAX_BYTES)) {
    return { status: 'malformed', reason: 'oversized' };
  }

  let fd;
  try {
    try {
      fd = fs.openSync(markerPath, fs.constants.O_RDONLY | O_NOFOLLOW);
    } catch (err) {
      if (err.code === 'ENOENT') return { status: 'missing' };
      if (err.code === 'ELOOP') return { status: 'unsafe', reason: 'symlink' };
      return { status: 'unreadable', code: err.code ?? null };
    }
    const opened = fs.fstatSync(fd, { bigint: true });
    if (!opened.isFile() || !sameObject(opened, before)) {
      return { status: 'unsafe', reason: 'changed-during-read' };
    }
    // Read one byte past the bound so growth after the size check is caught.
    const buffer = Buffer.alloc(PROJECT_OWNERSHIP_MARKER_MAX_BYTES + 1);
    let length = 0;
    while (length < buffer.length) {
      const read = fs.readSync(fd, buffer, length, buffer.length - length, length);
      if (read === 0) break;
      length += read;
    }
    if (length > PROJECT_OWNERSHIP_MARKER_MAX_BYTES) return { status: 'malformed', reason: 'oversized' };
    const token = parseProjectOwnershipMarker(buffer.subarray(0, length));
    return token === null ? { status: 'malformed', reason: 'invalid-format' } : { status: 'valid', token };
  } catch (err) {
    return { status: 'unreadable', code: err.code ?? null };
  } finally {
    if (fd !== undefined) {
      try { fs.closeSync(fd); } catch { /* read already complete or failed */ }
    }
  }
}

/**
 * Compare the marker against an expected token. No repair is attempted.
 *
 * @returns {{ status: 'match' } | { status: 'mismatch' }
 *   | Exclude<ReturnType<typeof readProjectOwnershipMarker>, { status: 'valid' }>}
 */
export function verifyProjectOwnershipMarker(projectDir, expectedToken) {
  requireToken(expectedToken);
  const result = readProjectOwnershipMarker(projectDir);
  if (result.status !== 'valid') return result;
  return { status: result.token === expectedToken ? 'match' : 'mismatch' };
}
