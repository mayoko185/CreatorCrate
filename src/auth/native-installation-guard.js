import fs from 'node:fs';
import path from 'node:path';

/**
 * Names the native authentication owner keeps beneath the installation root
 * (APP_DATA_ROOT). The presence of any of them means the native owner has
 * established, is establishing, or has converted this installation's
 * authority.
 */
export const NATIVE_AUTHORITY_ARTIFACTS = Object.freeze([
  'authentication',
  'authentication-lifecycle.json',
  'authentication-retired',
]);

// Temporary publication siblings of the lifecycle evidence: an interrupted
// native initialization may leave only these behind.
const EVIDENCE_TEMPORARY_PREFIX = '.authentication-lifecycle.json.';

export class NativeInstallationError extends Error {
  constructor(message, { cause } = {}) {
    super(message, cause ? { cause } : undefined);
    this.name = 'NativeInstallationError';
  }
}

/**
 * Establishes that the installation at `appDataRoot` carries no native
 * authentication authority before a direct (unhosted) start opens the
 * application database or establishes the outgoing authentication.
 *
 * Only established absence permits the outgoing composition: every name is
 * examined with lstat (a symbolic link, a file where a directory belongs or
 * any other object counts as present), and an examination that fails for any
 * reason other than absence is refused, never read as permission. Nothing is
 * created, repaired or removed.
 */
export function assertNoNativeAuthority(appDataRoot, { lstat = fs.lstatSync, readdir = fs.readdirSync } = {}) {
  for (const name of NATIVE_AUTHORITY_ARTIFACTS) {
    const target = path.join(appDataRoot, name);
    try {
      lstat(target);
    } catch (err) {
      if (err?.code === 'ENOENT') continue;
      throw new NativeInstallationError(
        `cannot establish that "${name}" is absent from APP_DATA_ROOT (${err?.code ?? 'unknown error'}); `
        + 'this installation may belong to the native host, so the direct start is refused.',
        { cause: err },
      );
    }
    throw new NativeInstallationError(
      `APP_DATA_ROOT holds native authentication authority ("${name}"); `
      + 'this installation runs only under its native host (creatorcrate-native-worker --serve), '
      + 'so the direct start is refused.',
    );
  }
  let entries;
  try {
    entries = readdir(appDataRoot);
  } catch (err) {
    throw new NativeInstallationError(
      `cannot examine APP_DATA_ROOT for native authentication evidence (${err?.code ?? 'unknown error'}); `
      + 'the direct start is refused.',
      { cause: err },
    );
  }
  const partial = entries.find((entry) => String(entry).startsWith(EVIDENCE_TEMPORARY_PREFIX));
  if (partial !== undefined) {
    throw new NativeInstallationError(
      'APP_DATA_ROOT holds incomplete native authentication evidence; '
      + 'this installation runs only under its native host, so the direct start is refused.',
    );
  }
}
