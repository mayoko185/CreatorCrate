// Product and component versions (Semantic Versioning).
//
// `release-manifest.json` names the CreatorCrate product version and the
// Core, Web and Helper versions selected for it. Each component's version is
// authoritative in its own manifest: Core in
// native/creatorcrate-native/Cargo.toml, Web in package.json, Helper in
// helper/windows/src/OpenLocally/OpenLocally.csproj. The release manifest's
// component entries only identify the selected combination and must equal
// those declarations (scripts/check-release-versions.js).
//
// A product or component version is not a compatibility check. The worker
// protocol, database schema, authentication and recovery formats keep their
// own version and capability checks, and nothing here relaxes or replaces them.

import { execFileSync } from 'node:child_process';
import fs from 'node:fs';

// The SemVer 2.0.0 grammar (semver.org), without leading zeros.
const SEMVER = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-((?:0|[1-9]\d*|\d*[a-zA-Z-][0-9a-zA-Z-]*)(?:\.(?:0|[1-9]\d*|\d*[a-zA-Z-][0-9a-zA-Z-]*))*))?(?:\+([0-9a-zA-Z-]+(?:\.[0-9a-zA-Z-]+)*))?$/;

// A Git object name, abbreviated or full (SHA-1 or SHA-256 repositories).
const SOURCE_REVISION = /^[0-9a-f]{7,64}$/;

export const RELEASE_COMPONENTS = Object.freeze(['core', 'web', 'helper']);
export const RELEASE_MANIFEST_URL = new URL('../release-manifest.json', import.meta.url);
export const WEB_PACKAGE_URL = new URL('../package.json', import.meta.url);
export const BUNDLED_WORKER_PATH = '/app/native/bin/creatorcrate-native-worker';
const WORKER_NAME = 'creatorcrate-native-worker';

export class ReleaseVersionError extends Error {
  constructor(message) {
    super(message);
    this.name = 'ReleaseVersionError';
  }
}

export function isSemanticVersion(value) {
  return typeof value === 'string' && SEMVER.test(value);
}

function isPlainObject(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function sameKeys(object, expected) {
  const keys = Object.keys(object);
  return keys.length === expected.length && expected.every((key) => Object.hasOwn(object, key));
}

/**
 * Parses the release manifest text strictly: exactly `product` and
 * `components`, the components exactly core, web and helper, every value a
 * semantic version. Returns a frozen `{ product, components }`.
 */
export function parseReleaseManifest(text) {
  let manifest;
  try {
    manifest = JSON.parse(text);
  } catch (err) {
    throw new ReleaseVersionError(`release manifest is not valid JSON (${err.message})`);
  }
  if (!isPlainObject(manifest) || !sameKeys(manifest, ['product', 'components'])) {
    throw new ReleaseVersionError('release manifest must contain exactly "product" and "components"');
  }
  if (!isSemanticVersion(manifest.product)) {
    throw new ReleaseVersionError(`release manifest product version ${JSON.stringify(manifest.product)} is not a semantic version`);
  }
  const { components } = manifest;
  if (!isPlainObject(components) || !sameKeys(components, RELEASE_COMPONENTS)) {
    throw new ReleaseVersionError(`release manifest components must be exactly ${RELEASE_COMPONENTS.join(', ')}`);
  }
  for (const name of RELEASE_COMPONENTS) {
    if (!isSemanticVersion(components[name])) {
      throw new ReleaseVersionError(`release manifest ${name} version ${JSON.stringify(components[name])} is not a semantic version`);
    }
  }
  return Object.freeze({
    product: manifest.product,
    components: Object.freeze(Object.fromEntries(RELEASE_COMPONENTS.map((name) => [name, components[name]]))),
  });
}

/**
 * Reads the release manifest and the running Web's own package version.
 * `web` is the version of this Web code; `components.web` is the version the
 * product manifest selected.
 */
export function loadReleaseVersions({ manifestUrl = RELEASE_MANIFEST_URL, packageUrl = WEB_PACKAGE_URL } = {}) {
  const manifest = parseReleaseManifest(fs.readFileSync(manifestUrl, 'utf8'));
  const web = JSON.parse(fs.readFileSync(packageUrl, 'utf8')).version;
  if (!isSemanticVersion(web)) {
    throw new ReleaseVersionError(`package.json version ${JSON.stringify(web)} is not a semantic version`);
  }
  return Object.freeze({ ...manifest, web });
}

/**
 * The read-only Settings presentation. `runningCore` is the version the
 * connected Core reported in its protocol handshake, or null when this Web
 * was not launched by a Core. The Helper entry is the version selected for
 * this release (the bundled installer), never a version installed on a PC.
 */
export function describeReleaseVersions(versions, runningCore = null) {
  if (!versions) return null;
  const { product, components, web } = versions;
  return Object.freeze({
    product,
    core: Object.freeze({
      selected: components.core,
      running: typeof runningCore === 'string' && runningCore !== '' ? runningCore : null,
    }),
    web: Object.freeze({ selected: components.web, running: web }),
    helper: Object.freeze({ selected: components.helper }),
  });
}

function defaultWorkerVersion() {
  return execFileSync(BUNDLED_WORKER_PATH, ['--version'], { encoding: 'utf8', timeout: 10_000 });
}

/**
 * Image build check (Dockerfile runtime stage): the product version the
 * build labels the image with, the bundled Core, the Web package and the
 * release manifest must agree, and a supplied source revision must be a Git
 * object name. An empty revision means none was supplied; it is never
 * derived or guessed here. Throws ReleaseVersionError on any mismatch.
 */
export function verifyImageVersions({
  env = process.env,
  readWorkerVersion = defaultWorkerVersion,
  manifestUrl = RELEASE_MANIFEST_URL,
  packageUrl = WEB_PACKAGE_URL,
} = {}) {
  const versions = loadReleaseVersions({ manifestUrl, packageUrl });
  const problems = [];
  const labelled = env.CREATORCRATE_VERSION ?? '';
  if (labelled !== versions.product) {
    problems.push(`image version ${JSON.stringify(labelled)} differs from product version ${versions.product}`);
  }
  const revision = env.CREATORCRATE_REVISION ?? '';
  if (revision !== '' && !SOURCE_REVISION.test(revision)) {
    problems.push(`source revision ${JSON.stringify(revision)} is not a lowercase hexadecimal Git object name`);
  }
  const line = String(readWorkerVersion()).trim();
  const match = /^(\S+) (\S+)$/.exec(line);
  if (!match || match[1] !== WORKER_NAME) {
    problems.push(`bundled Core reported ${JSON.stringify(line)} instead of "${WORKER_NAME} <version>"`);
  } else if (match[2] !== versions.components.core) {
    problems.push(`bundled Core ${match[2]} differs from selected Core ${versions.components.core}`);
  }
  if (versions.web !== versions.components.web) {
    problems.push(`Web package ${versions.web} differs from selected Web ${versions.components.web}`);
  }
  if (problems.length > 0) throw new ReleaseVersionError(problems.join('; '));
  return Object.freeze({ ...versions, revision: revision === '' ? null : revision });
}
