/**
 * Recovery Details markup on /projects/:id/assets: the dialog and its entry
 * points render hidden (the client reveals them from the records-only GET),
 * archived projects word it as read-only, and rendering the page asks
 * recovery nothing and observes no recovery file.
 */
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createApp } from './helpers/app.js';
import { closeDatabase } from '../src/db.js';
import { installationAuthentication } from './helpers/native-authentication-double.js';
import { getDisabledModeCsrf } from './helpers/auth.js';
import { openTestDatabase } from './helpers/database.js';
import { processingClientDouble } from './helpers/processing-client-double.js';

function tag(html, attribute) {
  return html.match(new RegExp(`<[a-z]+\\b[^>]*\\s${attribute}(?![\\w-])[^>]*>`))?.[0] || '';
}

describe('Recovery Details markup', () => {
  let db;
  let app;
  let tmpDir;
  let projectsRoot;
  let agent;
  let csrfToken;
  let view;

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-recovery-details-'));
    projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(projectsRoot, { recursive: true });
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    const appDataRoot = path.join(tmpDir, 'app');
    fs.mkdirSync(appDataRoot, { recursive: true });
    const authentication = installationAuthentication(appDataRoot);
    view = vi.fn();
    app = createApp({ appName: 'CreatorCrate', db, projectsRoot }, {
      appDataRoot,
      authentication,
      nativeRecoveryComposition: {
        createRecovery: () => ({ view }),
        createProcessing: () => processingClientDouble(),
      },
    });
    ({ agent, csrfToken } = await getDisabledModeCsrf(app, appDataRoot));
  });

  afterEach(() => {
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  async function createProject(title) {
    const res = await agent
      .post('/projects')
      .send(`title=${encodeURIComponent(title)}`)
      .send('status=tbd')
      .send('priority=normal')
      .send('_csrf=' + encodeURIComponent(csrfToken))
      .set('Content-Type', 'application/x-www-form-urlencoded');
    return Number(res.headers.location.replace('/projects/', ''));
  }

  it('renders the dialog and hidden entry points for an unarchived project', async () => {
    const id = await createProject('Recovery Markup');
    const res = await agent.get(`/projects/${id}/assets`).expect(200);
    const html = res.text;

    const dialog = tag(html, 'id="processing-recovery-details-dialog"');
    expect(dialog).toContain('data-app-dialog');
    expect(dialog).toContain('aria-labelledby="processing-recovery-details-dialog-title"');
    expect(dialog).not.toContain('data-dialog-backdrop-static');
    expect(html).toContain('<h2 id="processing-recovery-details-dialog-title">Recovery Details</h2>');
    const card = tag(html, 'data-recovery-details');
    expect(card).toContain(`data-project-id="${id}"`);
    expect(card).toMatch(/data-csrf="[^"]+"/);
    expect(tag(html, 'data-recovery-details-status')).toContain('aria-live="polite"');
    expect(tag(html, 'data-recovery-details-error')).toContain('role="alert"');
    expect(tag(html, 'data-recovery-details-unadopted')).toMatch(/\shidden\b/);
    expect(html).toContain('data-recovery-details-check');
    expect(html).toContain('data-recovery-details-history');
    expect(html).toContain('Resolved recovery history');
    expect(html).toContain('CreatorCrate automatically retries recovery it can safely continue, such as when storage returns, and leaves decisions to you.');
    expect(html).toContain('Check again inspects the project\'s files immediately.');
    // The outgoing evidence controls are gone, and no text promises them.
    expect(html).not.toMatch(/data-recovery-details-(?:manual-scan|refresh|native)|Run Manual Scan|Manual recovery required/);

    // One page entry point plus one in each Processing dialog footer, all hidden until GET.
    const entryPoints = html.match(/<div class="processing-recovery-entry-point[^"]*"[^>]*>/g) || [];
    expect(entryPoints).toHaveLength(6);
    for (const entry of entryPoints) {
      expect(entry).toContain('data-recovery-details-entry');
      expect(entry).toMatch(/\shidden\b/);
    }
    expect(html.match(/data-recovery-entry-variant="gated"[^>]*hidden/g)).toHaveLength(6);
    expect(html.match(/data-recovery-entry-variant="unadopted"[^>]*hidden/g)).toHaveLength(6);
    expect(html.match(/data-recovery-entry-variant="evidence"[^>]*hidden/g)).toHaveLength(6);
    // The page entry point sits outside the live-filtered asset region.
    expect(html.indexOf('processing-recovery-entry-point--page')).toBeLessThan(html.indexOf('data-project-assets-live-region'));
    expect(html.match(/data-dialog-open="processing-recovery-details-dialog"/g)).toHaveLength(18);
    // Rendering the page asks recovery nothing: the client reads the records on open.
    expect(view).not.toHaveBeenCalled();
  });

  async function archive(id) {
    await agent.post(`/projects/${id}/archive`).send('_csrf=' + encodeURIComponent(csrfToken))
      .set('Content-Type', 'application/x-www-form-urlencoded');
    expect(app.locals.projectService.findById(id).archived_at).toBeTruthy();
  }

  it('renders one read-only dialog and page entry point for an archived project', async () => {
    const id = await createProject('Archived Recovery Markup');
    await archive(id);
    const html = (await agent.get(`/projects/${id}/assets`).expect(200)).text;
    // Exactly one dialog and one page entry point (Processing dialogs stay absent).
    expect(html.match(/id="processing-recovery-details-dialog"/g)).toHaveLength(1);
    const card = tag(html, 'data-recovery-details');
    expect(card).toContain(`data-project-id="${id}"`);
    expect(card).toContain('data-recovery-details-read-only');
    const entryPoints = html.match(/<div class="processing-recovery-entry-point[^"]*"[^>]*>/g) || [];
    expect(entryPoints).toHaveLength(1);
    expect(entryPoints[0]).toContain('processing-recovery-entry-point--page');
    expect(entryPoints[0]).toMatch(/\shidden\b/);
    expect(html).not.toContain('data-processing-root');
    expect(html.match(/data-recovery-entry-variant="(gated|unadopted|evidence)"[^>]*hidden/g)).toHaveLength(3);
    expect(html).toContain('This archived project is read-only: its files are only checked, never changed.');
    // Recovery never resumes by itself in an archived project.
    expect(html).not.toContain('automatically retries');
    expect(html).not.toContain('Processing is restricted for this project until');
    expect(html).not.toContain('Processing is not blocked.');
  });

  it('marks no unarchived project read-only', async () => {
    const id = await createProject('Unarchived Recovery Controls');
    const html = (await agent.get(`/projects/${id}/assets`).expect(200)).text;
    expect(tag(html, 'data-recovery-details')).not.toContain('data-recovery-details-read-only');
  });
});
