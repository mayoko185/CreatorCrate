/**
 * Phase 10.5C — Remaining release-page integration coverage.
 *
 * Focused Release, workflow, Calendar, asset-browser, and shared-component
 * suites own the historical consolidation contracts. This file retains the
 * distinct release-detail heading integration that is not covered elsewhere.
 */
import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createApp } from './helpers/app.js';
import { closeDatabase } from '../src/db.js';
import { installationAuthentication } from './helpers/native-authentication-double.js';
import { getDisabledModeCsrf } from './helpers/auth.js';
import { keyedReleasesPost } from './helpers/keyed-creation-post.js';
import { openTestDatabase } from './helpers/database.js';

function countTags(html, tag) {
  const re = new RegExp(`<${tag}[\\s>]`, 'g');
  return (html.match(re) || []).length;
}

describe('Phase 10.5C: Release page visual consolidation', () => {
  let db;
  let tmpDir;
  let agent;
  let csrfToken;

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-105c-'));
    const projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(projectsRoot, { recursive: true });
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    const appDataRoot = path.join(tmpDir, 'app');
    fs.mkdirSync(appDataRoot, { recursive: true });
    const authentication = installationAuthentication(appDataRoot);
    const app = createApp(
      { appName: 'CreatorCrate', db, projectsRoot },
      { appDataRoot, authentication },
    );
    ({ agent, csrfToken } = await getDisabledModeCsrf(app, appDataRoot));
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('release detail has exactly one h1', async () => {
    const projectResponse = await agent
      .post('/projects')
      .send('title=Detail+H1+Test')
      .send('status=tbd')
      .send('priority=normal')
      .set('Content-Type', 'application/x-www-form-urlencoded')
      .send('_csrf=' + encodeURIComponent(csrfToken))
      .expect(302);
    const projectId = projectResponse.headers.location.replace('/projects/', '');

    const releaseResponse = await keyedReleasesPost(agent)
      .send(`projectId=${projectId}`)
      .send('title=H1+Detail+Release')
      .set('Content-Type', 'application/x-www-form-urlencoded')
      .send('_csrf=' + encodeURIComponent(csrfToken))
      .expect(303);

    const detailResponse = await agent.get(releaseResponse.headers.location).expect(200);
    expect(countTags(detailResponse.text, 'h1')).toBe(1);
  });
});
