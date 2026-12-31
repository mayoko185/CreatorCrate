import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import {
  PROJECT_OWNERSHIP_MARKER_FILENAME,
  PROJECT_OWNERSHIP_MARKER_MAX_BYTES,
  ProjectOwnershipMarkerError,
  createProjectOwnershipMarker,
  isValidProjectOwnershipToken,
  parseProjectOwnershipMarker,
  projectOwnershipMarkerPath,
  readProjectOwnershipMarker,
  verifyProjectOwnershipMarker,
} from '../helpers/project-records.js';

// Version-1 on-disk format: "creatorcrate-owner/1 <64 lowercase hex>\n".
const TOKEN_X = 'a'.repeat(64);
const TOKEN_Y = 'b'.repeat(64);
const MARKER_X = `creatorcrate-owner/1 ${TOKEN_X}\n`;

function trySymlink(target, linkPath, type) {
  try {
    fs.symlinkSync(target, linkPath, type);
    return true;
  } catch (err) {
    if (['EPERM', 'EACCES', 'ENOSYS'].includes(err.code)) return false;
    throw err;
  }
}

describe('project ownership marker', () => {
  let tmpDir;
  let projectDir;
  let markerPath;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-owner-marker-'));
    projectDir = path.join(tmpDir, '000001-project');
    fs.mkdirSync(projectDir);
    markerPath = path.join(projectDir, PROJECT_OWNERSHIP_MARKER_FILENAME);
  });

  afterEach(() => {
    vi.restoreAllMocks();
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  describe('token', () => {
    it('rejects malformed tokens', () => {
      for (const value of [
        '', 'a'.repeat(63), 'a'.repeat(65), 'A'.repeat(64), `${'a'.repeat(63)}g`,
        ` ${'a'.repeat(63)}`, `${'a'.repeat(64)}\n`, null, undefined, 42,
      ]) {
        expect(isValidProjectOwnershipToken(value)).toBe(false);
      }
    });
  });

  describe('format', () => {
    it('parses only the exact representation', () => {
      expect(parseProjectOwnershipMarker(Buffer.from(MARKER_X))).toBe(TOKEN_X);
      for (const text of [
        '',
        MARKER_X.trimEnd(),
        `${MARKER_X}\n`,
        MARKER_X.replace('\n', '\r\n'),
        `﻿${MARKER_X}`,
        ` ${MARKER_X}`,
        MARKER_X.replace('/1 ', '/2 '),
        MARKER_X.replace('/1 ', '/1  ').slice(0, -2) + '\n',
        MARKER_X.replace(TOKEN_X, TOKEN_X.toUpperCase()),
        `creatorcrate-owner/1 ${'a'.repeat(63)}\n`,
      ]) {
        expect(parseProjectOwnershipMarker(Buffer.from(text))).toBeNull();
      }
      const invalidUtf8 = Buffer.from(MARKER_X);
      invalidUtf8[25] = 0xff;
      expect(parseProjectOwnershipMarker(invalidUtf8)).toBeNull();
    });

    it('places the marker directly inside the project directory', () => {
      expect(projectOwnershipMarkerPath(projectDir)).toBe(markerPath);
      expect(() => projectOwnershipMarkerPath('relative/dir')).toThrow(ProjectOwnershipMarkerError);
    });
  });

  describe('read', () => {
    it('reads and verifies a marker', () => {
      expect(createProjectOwnershipMarker(projectDir, TOKEN_X)).toEqual({ status: 'created' });
      expect(fs.readFileSync(markerPath, 'utf8')).toBe(MARKER_X);
      expect(fs.readdirSync(projectDir)).toEqual([PROJECT_OWNERSHIP_MARKER_FILENAME]);
      expect(readProjectOwnershipMarker(projectDir)).toEqual({ status: 'valid', token: TOKEN_X });
    });

    it('reports a missing marker', () => {
      expect(readProjectOwnershipMarker(projectDir)).toEqual({ status: 'missing' });
    });

    it('reports malformed and oversized markers', () => {
      fs.writeFileSync(markerPath, MARKER_X.replace('\n', '\r\n'));
      expect(readProjectOwnershipMarker(projectDir)).toEqual({ status: 'malformed', reason: 'invalid-format' });

      fs.writeFileSync(markerPath, '');
      expect(readProjectOwnershipMarker(projectDir)).toEqual({ status: 'malformed', reason: 'invalid-format' });

      fs.writeFileSync(markerPath, MARKER_X.repeat(4));
      expect(Buffer.byteLength(MARKER_X.repeat(4))).toBeGreaterThan(PROJECT_OWNERSHIP_MARKER_MAX_BYTES);
      expect(readProjectOwnershipMarker(projectDir)).toEqual({ status: 'malformed', reason: 'oversized' });
    });

    it('reports a directory at the marker path as unsafe', () => {
      fs.mkdirSync(markerPath);
      expect(readProjectOwnershipMarker(projectDir)).toEqual({ status: 'unsafe', reason: 'not-regular-file' });
    });

    it('reports a symlinked marker as unsafe without following it', (ctx) => {
      const target = path.join(tmpDir, 'elsewhere');
      fs.writeFileSync(target, MARKER_X);
      if (!trySymlink(target, markerPath, 'file')) ctx.skip();
      expect(readProjectOwnershipMarker(projectDir)).toEqual({ status: 'unsafe', reason: 'symlink' });
      expect(verifyProjectOwnershipMarker(projectDir, TOKEN_X)).toEqual({ status: 'unsafe', reason: 'symlink' });
      expect(createProjectOwnershipMarker(projectDir, TOKEN_Y)).toEqual({ status: 'exists' });
      expect(fs.readFileSync(target, 'utf8')).toBe(MARKER_X);
    });

    it('reports a symlinked project directory as unsafe', (ctx) => {
      fs.writeFileSync(markerPath, MARKER_X);
      const linkedDir = path.join(tmpDir, 'linked');
      if (!trySymlink(projectDir, linkedDir, 'junction')) ctx.skip();
      expect(readProjectOwnershipMarker(linkedDir)).toMatchObject({ status: 'unsafe' });
    });

    it('keeps I/O failure distinct from a mismatch', () => {
      fs.writeFileSync(markerPath, MARKER_X);
      vi.spyOn(fs, 'readSync').mockImplementation(() => {
        throw Object.assign(new Error('EIO'), { code: 'EIO' });
      });
      expect(readProjectOwnershipMarker(projectDir)).toEqual({ status: 'unreadable', code: 'EIO' });
      expect(verifyProjectOwnershipMarker(projectDir, TOKEN_Y)).toEqual({ status: 'unreadable', code: 'EIO' });
    });

    it('keeps a permission failure on open distinct from a mismatch', () => {
      fs.writeFileSync(markerPath, MARKER_X);
      vi.spyOn(fs, 'openSync').mockImplementation(() => {
        throw Object.assign(new Error('EACCES'), { code: 'EACCES' });
      });
      expect(readProjectOwnershipMarker(projectDir)).toEqual({ status: 'unreadable', code: 'EACCES' });
    });
  });

  describe('verify', () => {
    it('distinguishes match, mismatch, missing, malformed, and unsafe', () => {
      expect(verifyProjectOwnershipMarker(projectDir, TOKEN_X)).toEqual({ status: 'missing' });

      createProjectOwnershipMarker(projectDir, TOKEN_X);
      expect(verifyProjectOwnershipMarker(projectDir, TOKEN_X)).toEqual({ status: 'match' });
      expect(verifyProjectOwnershipMarker(projectDir, TOKEN_Y)).toEqual({ status: 'mismatch' });

      fs.writeFileSync(markerPath, 'garbage');
      expect(verifyProjectOwnershipMarker(projectDir, TOKEN_X)).toMatchObject({ status: 'malformed' });

      fs.rmSync(markerPath);
      fs.mkdirSync(markerPath);
      expect(verifyProjectOwnershipMarker(projectDir, TOKEN_X)).toMatchObject({ status: 'unsafe' });
    });

    it('never modifies a mismatching marker', () => {
      createProjectOwnershipMarker(projectDir, TOKEN_Y);
      verifyProjectOwnershipMarker(projectDir, TOKEN_X);
      expect(fs.readFileSync(markerPath, 'utf8')).toBe(`creatorcrate-owner/1 ${TOKEN_Y}\n`);
    });

    it('rejects an invalid expected token', () => {
      expect(() => verifyProjectOwnershipMarker(projectDir, 'bad')).toThrow(ProjectOwnershipMarkerError);
    });
  });

  describe('logical portability', () => {
    it('keeps the token when the project directory is renamed or moved', () => {
      createProjectOwnershipMarker(projectDir, TOKEN_X);
      const renamed = path.join(tmpDir, '000001-renamed');
      fs.renameSync(projectDir, renamed);
      expect(verifyProjectOwnershipMarker(renamed, TOKEN_X)).toEqual({ status: 'match' });

      const otherRoot = path.join(tmpDir, 'other-root');
      fs.mkdirSync(otherRoot);
      const moved = path.join(otherRoot, '000001-renamed');
      fs.renameSync(renamed, moved);
      expect(readProjectOwnershipMarker(moved)).toEqual({ status: 'valid', token: TOKEN_X });
    });

    it('carries the same logical token in a marker-preserving copy', () => {
      createProjectOwnershipMarker(projectDir, TOKEN_X);
      const copy = path.join(tmpDir, 'copy');
      fs.cpSync(projectDir, copy, { recursive: true });
      expect(readProjectOwnershipMarker(copy)).toEqual({ status: 'valid', token: TOKEN_X });
    });
  });
});
