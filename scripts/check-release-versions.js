#!/usr/bin/env node
// Verifies that release-manifest.json agrees with every authoritative version
// declaration in the repository: Core (Cargo.toml and its Cargo.lock entry),
// Web (package.json), Helper (OpenLocally.csproj and the installer script) and
// the Dockerfile's default image version. Reads files only; changes nothing.
//
//   node scripts/check-release-versions.js
//
// Exits 0 when consistent, 1 with one line per problem otherwise.
import fs from 'node:fs';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { isSemanticVersion, parseReleaseManifest } from '../src/release-versions.js';

export const RELEASE_VERSION_SOURCES = Object.freeze({
  manifest: 'release-manifest.json',
  webPackage: 'package.json',
  coreCargo: 'native/creatorcrate-native/Cargo.toml',
  cargoLock: 'native/Cargo.lock',
  coreCrate: 'creatorcrate-native',
  helperProject: 'helper/windows/src/OpenLocally/OpenLocally.csproj',
  helperInstaller: 'helper/windows/installer/CreatorCrate.OpenLocally.iss',
  dockerfile: 'Dockerfile',
});

// The `version` of a TOML table whose header line is exactly `[table]`; only
// the plain `version = "x"` form these manifests use is recognized.
function tomlTableVersion(text, table) {
  let inTable = false;
  for (const raw of text.split(/\r?\n/)) {
    const line = raw.trim();
    if (line.startsWith('[')) {
      inTable = line === `[${table}]`;
      continue;
    }
    const match = inTable && /^version\s*=\s*"([^"]*)"\s*(?:#.*)?$/.exec(line);
    if (match) return match[1];
  }
  return null;
}

// Every `version` recorded for `[[package]]` entries named `crate`.
function cargoLockVersions(text, crate) {
  const versions = [];
  for (const block of text.split(/\r?\n(?=\[\[package\]\])/)) {
    if (!block.startsWith('[[package]]')) continue;
    const name = /^name = "([^"]*)"$/m.exec(block)?.[1];
    const version = /^version = "([^"]*)"$/m.exec(block)?.[1];
    if (name === crate) versions.push(version ?? null);
  }
  return versions;
}

function singleMatch(text, pattern) {
  const matches = [...text.matchAll(pattern)];
  return matches.length === 1 ? matches[0][1] : null;
}

/**
 * Returns the problems found in the given source texts (an empty array when
 * consistent). `sources` holds the text of each RELEASE_VERSION_SOURCES file.
 */
export function releaseVersionProblems(sources) {
  let manifest;
  try {
    manifest = parseReleaseManifest(sources.manifest);
  } catch (err) {
    return [err.message];
  }
  const problems = [];
  const expect = (what, actual, expected) => {
    if (actual === null || actual === undefined) problems.push(`${what}: no version declaration found`);
    else if (!isSemanticVersion(actual)) problems.push(`${what}: ${JSON.stringify(actual)} is not a semantic version`);
    else if (actual !== expected) problems.push(`${what}: ${actual} differs from release manifest ${expected}`);
  };
  const { core, web, helper } = manifest.components;

  expect(`Core ${RELEASE_VERSION_SOURCES.coreCargo} [package]`, tomlTableVersion(sources.coreCargo, 'package'), core);
  const locked = cargoLockVersions(sources.cargoLock, RELEASE_VERSION_SOURCES.coreCrate);
  if (locked.length !== 1) {
    problems.push(`Core ${RELEASE_VERSION_SOURCES.cargoLock}: expected one "${RELEASE_VERSION_SOURCES.coreCrate}" entry, found ${locked.length}`);
  } else {
    expect(`Core ${RELEASE_VERSION_SOURCES.cargoLock}`, locked[0], core);
  }

  let webPackage = null;
  try {
    webPackage = JSON.parse(sources.webPackage);
  } catch {
    problems.push(`Web ${RELEASE_VERSION_SOURCES.webPackage}: not valid JSON`);
  }
  if (webPackage !== null) expect(`Web ${RELEASE_VERSION_SOURCES.webPackage}`, webPackage?.version, web);

  expect(`Helper ${RELEASE_VERSION_SOURCES.helperProject} <Version>`,
    singleMatch(sources.helperProject, /<Version>\s*([^<\s]*)\s*<\/Version>/g), helper);
  // The installer's display and file versions derive from MyAppVersion
  // (AppVersion={#MyAppVersion}, enforced by validate-installer.ps1), so the
  // define is the installer's one version declaration.
  expect(`Helper installer ${RELEASE_VERSION_SOURCES.helperInstaller} MyAppVersion`,
    singleMatch(sources.helperInstaller, /^#define MyAppVersion "([^"]*)"\s*$/gm), helper);

  expect(`Image ${RELEASE_VERSION_SOURCES.dockerfile} ARG CREATORCRATE_VERSION default`,
    singleMatch(sources.dockerfile, /^ARG CREATORCRATE_VERSION=(\S*)\s*$/gm), manifest.product);
  return problems;
}

export function readReleaseVersionSources(root) {
  return Object.fromEntries(Object.entries(RELEASE_VERSION_SOURCES)
    .filter(([key]) => key !== 'coreCrate')
    .map(([key, file]) => [key, fs.readFileSync(path.join(root, file), 'utf8')]));
}

function main() {
  const root = fileURLToPath(new URL('..', import.meta.url));
  const problems = releaseVersionProblems(readReleaseVersionSources(root));
  if (problems.length > 0) {
    for (const problem of problems) console.error(`release version mismatch: ${problem}`);
    process.exitCode = 1;
    return;
  }
  const manifest = parseReleaseManifest(fs.readFileSync(path.join(root, RELEASE_VERSION_SOURCES.manifest), 'utf8'));
  const { core, web, helper } = manifest.components;
  console.log(`release versions consistent: product ${manifest.product}, core ${core}, web ${web}, helper ${helper}`);
}

if (process.argv[1] && import.meta.url === pathToFileURL(path.resolve(process.argv[1])).href) {
  main();
}
