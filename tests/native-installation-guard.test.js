// The direct (unhosted) start's examination of native authentication
// authority: only established absence permits the outgoing
// composition. Process-level refusals against actual installations are
// qualified under the release worker's fixture; these cover evidence that
// cannot be examined.
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { assertNoNativeAuthority, NATIVE_AUTHORITY_ARTIFACTS, NativeInstallationError } from '../src/auth/native-installation-guard.js';

const roots = [];
function root() {
  const dir = fs.mkdtempSync(path.join(process.env.TEMP || os.tmpdir(), 'cc-native-guard-'));
  roots.push(dir);
  return dir;
}
afterEach(() => {
  for (const dir of roots.splice(0)) fs.rmSync(dir, { recursive: true, force: true });
});
const errno = (code) => Object.assign(new Error(code), { code });

describe('native installation guard', () => {
  it('permits only an installation with none of the native names', () => {
    expect(() => assertNoNativeAuthority(root())).not.toThrow();
    for (const name of NATIVE_AUTHORITY_ARTIFACTS) {
      const dir = root();
      fs.writeFileSync(path.join(dir, name), '');
      expect(() => assertNoNativeAuthority(dir)).toThrow(NativeInstallationError);
    }
    const interrupted = root();
    fs.writeFileSync(path.join(interrupted, '.authentication-lifecycle.json.abc.tmp'), '');
    expect(() => assertNoNativeAuthority(interrupted)).toThrow(/incomplete native authentication evidence/);
  });

  it('refuses when a name cannot be examined, never reading the failure as absence', () => {
    for (const code of ['EACCES', 'EIO', 'ELOOP', 'ENAMETOOLONG', undefined]) {
      const lstat = (target) => {
        if (target.endsWith('authentication-lifecycle.json')) throw errno(code);
        throw errno('ENOENT');
      };
      expect(() => assertNoNativeAuthority('/root', { lstat, readdir: () => [] })).toThrow(/cannot establish/);
    }
  });

  it('refuses when the installation root cannot be listed', () => {
    const lstat = () => { throw errno('ENOENT'); };
    const readdir = () => { throw errno('EACCES'); };
    expect(() => assertNoNativeAuthority('/root', { lstat, readdir })).toThrow(/cannot examine APP_DATA_ROOT/);
  });

  it('examines without following a link: a dangling link is present', () => {
    const dir = root();
    try {
      fs.symlinkSync(path.join(dir, 'missing-target'), path.join(dir, 'authentication'));
    } catch {
      return; // Links are unavailable here (for example without Windows developer mode).
    }
    expect(() => assertNoNativeAuthority(dir)).toThrow(/native authentication authority/);
  });
});
