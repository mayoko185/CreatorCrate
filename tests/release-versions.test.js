/**
 * Product and component versioning: the release manifest's strict form, its
 * consistency with each component's authoritative declaration, the image
 * build check and the authenticated read-only Settings presentation.
 */
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import request from 'supertest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { servingCatalogue } from './helpers/catalogue-core.js';
import { createApp } from './helpers/app.js';
import { closeDatabase } from '../src/db.js';
import {
  describeReleaseVersions,
  isSemanticVersion,
  loadReleaseVersions,
  parseReleaseManifest,
  ReleaseVersionError,
  verifyImageVersions,
} from '../src/release-versions.js';
import { readReleaseVersionSources, releaseVersionProblems } from '../scripts/check-release-versions.js';
import { authenticate, AUTH_CONFIG } from './helpers/auth.js';
import { openTestDatabase } from './helpers/database.js';

const ROOT = fileURLToPath(new URL('..', import.meta.url));

const manifestText = (product, core, web, helper) =>
  JSON.stringify({ product, components: { core, web, helper } });

describe('release manifest form', () => {
  it('accepts exactly a product version and the three component versions', () => {
    const manifest = parseReleaseManifest(manifestText('0.1.0', '0.2.0-rc.1', '0.1.0', '1.3.1'));
    expect(manifest).toEqual({ product: '0.1.0', components: { core: '0.2.0-rc.1', web: '0.1.0', helper: '1.3.1' } });
    expect(Object.isFrozen(manifest.components)).toBe(true);
  });

  it.each([
    ['invalid JSON', '{'],
    ['an array', '[]'],
    ['an unknown top-level key', JSON.stringify({ product: '0.1.0', components: { core: '0.1.0', web: '0.1.0', helper: '1.3.1' }, revision: 'abc' })],
    ['a missing component', JSON.stringify({ product: '0.1.0', components: { core: '0.1.0', web: '0.1.0' } })],
    ['an unknown component', JSON.stringify({ product: '0.1.0', components: { core: '0.1.0', web: '0.1.0', helper: '1.3.1', desktop: '0.1.0' } })],
    ['a two-part product version', manifestText('0.1', '0.1.0', '0.1.0', '1.3.1')],
    ['a leading zero', manifestText('0.01.0', '0.1.0', '0.1.0', '1.3.1')],
    ['a non-string component version', JSON.stringify({ product: '0.1.0', components: { core: 1, web: '0.1.0', helper: '1.3.1' } })],
  ])('rejects %s', (_name, text) => {
    expect(() => parseReleaseManifest(text)).toThrow(ReleaseVersionError);
  });

  it('recognizes Semantic Versioning 2.0.0 forms only', () => {
    for (const valid of ['0.1.0', '1.3.1', '1.0.0-rc.1', '2.10.3+build.7']) expect(isSemanticVersion(valid)).toBe(true);
    for (const invalid of ['v1.0.0', '1.0', '1.0.0.0', '01.0.0', '1.0.0-', '', null]) expect(isSemanticVersion(invalid)).toBe(false);
  });
});

describe('repository version consistency', () => {
  const sources = readReleaseVersionSources(ROOT);

  it('agrees with every authoritative component declaration', () => {
    expect(releaseVersionProblems(sources)).toEqual([]);
  });

  it('selects the Web version this package declares', () => {
    const versions = loadReleaseVersions();
    expect(versions.components.web).toBe(versions.web);
  });

  const mutations = [
    ['the Core crate', 'coreCargo', /^version = "[^"]*"$/m, 'version = "9.9.9"', /Core native\/creatorcrate-native\/Cargo\.toml/],
    ['the Core lock entry', 'cargoLock', /(name = "creatorcrate-native"\r?\nversion = )"[^"]*"/, '$1"9.9.9"', /Core native\/Cargo\.lock/],
    ['the Web package', 'webPackage', /"version": "[^"]*"/, '"version": "9.9.9"', /Web package\.json/],
    ['the Helper project', 'helperProject', /<Version>[^<]*<\/Version>/, '<Version>9.9.9</Version>', /Helper helper\/windows\/src\/OpenLocally\/OpenLocally\.csproj/],
    ['the Helper installer', 'helperInstaller', /^#define MyAppVersion "[^"]*"/m, '#define MyAppVersion "9.9.9"', /Helper installer/],
    ['the image version default', 'dockerfile', /^ARG CREATORCRATE_VERSION=.*$/m, 'ARG CREATORCRATE_VERSION=9.9.9', /Image Dockerfile/],
  ];

  it.each(mutations)('reports a mismatched declaration in %s', (_name, key, pattern, replacement, expected) => {
    expect(sources[key]).toMatch(pattern);
    const problems = releaseVersionProblems({ ...sources, [key]: sources[key].replace(pattern, replacement) });
    expect(problems).toHaveLength(1);
    expect(problems[0]).toMatch(expected);
    expect(problems[0]).toContain('9.9.9');
  });

  it('reports a missing declaration rather than passing it', () => {
    const problems = releaseVersionProblems({ ...sources, helperProject: '<Project></Project>' });
    expect(problems).toEqual([expect.stringMatching(/OpenLocally\.csproj <Version>: no version declaration found/)]);
  });

  it('reports an invalid release manifest', () => {
    expect(releaseVersionProblems({ ...sources, manifest: '{}' })).toHaveLength(1);
  });
});

describe('image version check', () => {
  let dir;
  let manifestUrl;
  let packageUrl;

  beforeEach(() => {
    dir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-release-versions-'));
    manifestUrl = pathToFileURL(path.join(dir, 'release-manifest.json'));
    packageUrl = pathToFileURL(path.join(dir, 'package.json'));
    fs.writeFileSync(manifestUrl, manifestText('0.4.0', '0.3.0', '0.2.0', '1.3.1'));
    fs.writeFileSync(packageUrl, JSON.stringify({ name: 'creatorcrate', version: '0.2.0' }));
  });

  afterEach(() => {
    fs.rmSync(dir, { recursive: true, force: true });
  });

  const verify = (env, line = 'creatorcrate-native-worker 0.3.0\n') =>
    verifyImageVersions({ env, readWorkerVersion: () => line, manifestUrl, packageUrl });

  it('passes a consistent image and records a supplied revision as supplied', () => {
    expect(verify({ CREATORCRATE_VERSION: '0.4.0', CREATORCRATE_REVISION: '' }).revision).toBeNull();
    const revision = '79069f6a7f9f4d3d720c73ee0b06b8ca96c390a9';
    expect(verify({ CREATORCRATE_VERSION: '0.4.0', CREATORCRATE_REVISION: revision }).revision).toBe(revision);
  });

  it.each([
    ['a different image version', { CREATORCRATE_VERSION: '0.4.1' }, undefined, /image version "0\.4\.1" differs/],
    ['a missing image version', {}, undefined, /image version "" differs/],
    ['a malformed revision', { CREATORCRATE_VERSION: '0.4.0', CREATORCRATE_REVISION: 'main' }, undefined, /source revision "main"/],
    ['a different bundled Core', { CREATORCRATE_VERSION: '0.4.0' }, 'creatorcrate-native-worker 0.3.1', /bundled Core 0\.3\.1 differs/],
    ['an unexpected Core identity', { CREATORCRATE_VERSION: '0.4.0' }, 'other-worker 0.3.0', /bundled Core reported/],
  ])('refuses %s', (_name, env, line, expected) => {
    expect(() => verify(env, line)).toThrow(expected);
  });

  it('refuses a Web package other than the selected Web', () => {
    fs.writeFileSync(packageUrl, JSON.stringify({ version: '0.2.1' }));
    expect(() => verify({ CREATORCRATE_VERSION: '0.4.0' })).toThrow(/Web package 0\.2\.1 differs from selected Web 0\.2\.0/);
  });
});

describe('version presentation model', () => {
  const versions = Object.freeze({ product: '0.4.0', components: { core: '0.3.0', web: '0.2.0', helper: '1.3.1' }, web: '0.2.0' });

  it('keeps the running Core apart from the selected Core', () => {
    expect(describeReleaseVersions(versions, '0.3.1')).toEqual({
      product: '0.4.0',
      core: { selected: '0.3.0', running: '0.3.1' },
      web: { selected: '0.2.0', running: '0.2.0' },
      helper: { selected: '1.3.1' },
    });
  });

  it('reports no running Core when none is connected, and nothing without a manifest', () => {
    expect(describeReleaseVersions(versions, null).core.running).toBeNull();
    expect(describeReleaseVersions(versions, '').core.running).toBeNull();
    expect(describeReleaseVersions(null, '0.3.0')).toBeNull();
  });
});

describe('Settings version presentation', () => {
  let tmpDir;
  let db;
  let projectsRoot;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-version-http-'));
    projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(projectsRoot, { recursive: true });
    db = openTestDatabase(path.join(tmpDir, 'creatorcrate.db'));
  });

  afterEach(() => {
    try { closeDatabase(db); } catch {}
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  const build = (opts = {}) => createApp(
    { appName: 'CreatorCrate', db, projectsRoot },
    { authConfig: AUTH_CONFIG, appDataRoot: tmpDir, autoScanIntervalMinutes: null, ...opts },
  );

  it('shows the product and component versions to an authenticated operator', async () => {
    const { agent } = await authenticate(build());
    const res = await agent.get('/settings').expect(200);
    const versions = loadReleaseVersions();
    expect(res.text).toContain('<h3>Version</h3>');
    expect(res.text).toContain(`CreatorCrate ${versions.product}</span>`);
    expect(res.text).toContain(`core_selected</span><span class="kv-value">${versions.components.core}</span>`);
    // Without a connected Core, no running Core version is claimed.
    expect(res.text).toContain('core_running</span><span class="kv-value">Not connected</span>');
    expect(res.text).toContain(`web</span><span class="kv-value">${versions.web}</span>`);
    expect(res.text).not.toContain('web_selected');
    expect(res.text).toContain(`windows_helper_installer</span><span class="kv-value">${versions.components.helper} (bundled download; installed copies may differ)</span>`);
  });

  it('shows a selected Web that differs from the running Web, and an unavailable manifest', async () => {
    const differing = { product: '0.4.0', components: { core: '0.3.0', web: '0.2.0', helper: '1.3.1' }, web: '0.2.1' };
    let res = await (await authenticate(build({ releaseVersions: differing }))).agent.get('/settings').expect(200);
    expect(res.text).toContain('web</span><span class="kv-value">0.2.1</span>');
    expect(res.text).toContain('web_selected</span><span class="kv-value">0.2.0</span>');

    res = await (await authenticate(build({ releaseVersions: null }))).agent.get('/settings').expect(200);
    expect(res.text).toContain('<h3>Version</h3>');
    expect(res.text).toContain('product</span><span class="kv-value">Unavailable</span>');
  });

  // The supervisor connection as createApp sees it: its state and its
  // handshake identity, which it keeps after the connection ends.
  const coreConnection = (state, version) => ({
    state,
    gated: true,
    jobs: true,
    recovery: true,
    identity: Object.freeze({
      protocol: 3, name: 'creatorcrate-native-worker', version, target: 'x86_64-unknown-linux-musl', profile: 'release',
    }),
  });
  const serving = (connection) => servingCatalogue(connection, () => db);
  const selected = Object.freeze({ product: '0.4.0', components: { core: '0.3.0', web: '0.2.0', helper: '1.3.1' }, web: '0.2.0' });
  const running = (text) => /core_running<\/span><span class="kv-value">([^<]*)<\/span>/.exec(text)?.[1];

  it('shows the version a ready Core reported beside the selected Core', async () => {
    const { agent } = await authenticate(build({ releaseVersions: selected, nativeConnection: serving(coreConnection('ready', '0.3.1')) }));
    const res = await agent.get('/settings').expect(200);
    expect(running(res.text)).toBe('0.3.1');
    expect(res.text).toContain('core_selected</span><span class="kv-value">0.3.0</span>');
  });

  it('shows a ready Core with the repository manifest as both running and selected', async () => {
    const versions = loadReleaseVersions();
    const { agent } = await authenticate(build({ nativeConnection: serving(coreConnection('ready', versions.components.core)) }));
    const res = await agent.get('/settings').expect(200);
    expect(running(res.text)).toBe(versions.components.core);
    expect(res.text).toContain(`core_selected</span><span class="kv-value">${versions.components.core}</span>`);
  });

  it('stops presenting a Core as running once its connection is no longer ready', async () => {
    const connection = coreConnection('ready', '0.3.1');
    const { agent } = await authenticate(build({ releaseVersions: selected, nativeConnection: serving(connection) }));
    expect(running((await agent.get('/settings').expect(200)).text)).toBe('0.3.1');
    for (const state of ['closing', 'closed', 'failed', 'starting']) {
      connection.state = state;
      const res = await agent.get('/settings').expect(200);
      expect(running(res.text), state).toBe('Not connected');
      // The selected Core is still the release's selection.
      expect(res.text).toContain('core_selected</span><span class="kv-value">0.3.0</span>');
    }
  });

  it('presents no running Core for a connection without a readiness state', async () => {
    const connection = coreConnection('ready', '0.3.1');
    const { agent } = await authenticate(build({ releaseVersions: selected, nativeConnection: serving(connection) }));
    delete connection.state;
    expect(running((await agent.get('/settings').expect(200)).text)).toBe('Not connected');
  });

  it('keeps the versions unavailable without a manifest, whatever Core reports', async () => {
    const { agent } = await authenticate(build({ releaseVersions: null, nativeConnection: serving(coreConnection('ready', '0.3.1')) }));
    const res = await agent.get('/settings').expect(200);
    expect(res.text).toContain('product</span><span class="kv-value">Unavailable</span>');
    expect(res.text).not.toContain('core_running');
  });

  it('exposes no version to an unauthenticated request or through the health route', async () => {
    const app = build();
    const product = loadReleaseVersions().product;
    const settings = await request(app).get('/settings');
    expect(settings.status).toBe(302);
    expect(settings.text).not.toContain('core_selected');
    const health = await request(app).get('/health');
    expect(Object.keys(health.body).sort()).toEqual(['database', 'status']);
    expect(health.text).not.toContain(product);
  });
});
