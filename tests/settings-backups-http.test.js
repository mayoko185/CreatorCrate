/**
 * Phase 11.2 — settings/backups HTTP integration tests.
 *
 * Tests the server-rendered backup management and guarded restore workflow.
 * What the native worker itself validates, publishes, deletes and restores is
 * tested with it (native/creatorcrate-native) and its client in
 * native-backup-client.test.js; here a double works on real files, so what
 * matters is the HTTP layer.
 */
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import request from 'supertest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { createApp } from './helpers/app.js';
import { NativeBackupError } from '../src/native/backup-client.js';
import { closeDatabase, openDatabase } from '../src/db.js';
import { readCreationGeneration } from '../src/data/creation-operation-repository.js';
import { createProcessingJobService } from '../src/services/processing-job-service.js';
import { createProjectOperationCoordinator } from '../src/services/project-operation-coordinator.js';
import {
  AUTO_SCAN_LAST_COMPLETED_AT_KEY,
  AUTO_SCAN_NEXT_SCHEDULED_AT_KEY,
} from '../src/services/automatic-project-scan-scheduler.js';
import { formatLocalDate, formatLocalTime } from '../src/util/date.js';
import { authenticate, AUTH_CONFIG, extractCsrfToken } from './helpers/auth.js';
import { createNativeRestoreDouble } from './helpers/native-restore-double.js';
import { openTestDatabase } from './helpers/database.js';
import { savedSettingsOf } from './helpers/saved-settings.js';

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const APP_NAME = 'CreatorCrate';
const AUTH_SETTINGS = {
  sessionTtlHours: 24,
  cookieSecure: false,
  trustProxy: false,
  hstsEnabled: false,
};

function countH1(html) {
  return (html.match(/<h1[\s>]/g) || []).length;
}

function renderedPath(value) {
  return value.split(path.sep).join('&#92;');
}

function navHrefs(html) {
  const re = /<a href="([^"]+)" class="app-nav-link"/g;
  const hrefs = [];
  let m;
  while ((m = re.exec(html)) !== null) hrefs.push(m[1]);
  return hrefs;
}

function activeNavKeys(html, expectedCurrentSettingsChild) {
  expect(html).not.toContain('<nav class="settings-nav"');
  expect(html).toContain('class="app-nav-item app-nav-item--active app-nav-item--has-children"');
  expect(html).toContain('class="mobile-nav-item mobile-nav-item--active mobile-nav-item--has-children"');
  expect(html).not.toMatch(/<a\b(?=[^>]*\bdata-nav-key="settings")(?=[^>]*\baria-current="page")[^>]*>/);

  const currentChildren = [...html.matchAll(
    /<a\b(?=[^>]*\bclass="(?:app-nav-child-link|mobile-nav-child-link)")(?=[^>]*\bdata-nav-key="(settings-[^"]+)")(?=[^>]*\baria-current="page")[^>]*>(?:(?!<\/a>)[\s\S])*?<span class="app-nav-child-label">([^<]+)<\/span>\s*<\/a>/g,
  )];
  expect(currentChildren).toHaveLength(2);
  expect(new Set(currentChildren.map((match) => match[1]))).toEqual(new Set([expectedCurrentSettingsChild]));

  const activeParents = [...html.matchAll(
    /<li class="(?:app-nav-item|mobile-nav-item)[^"]*--active[^"]*">[\s\S]*?<a href="[^"]+" class="(?:app-nav-link|mobile-nav-link)" data-nav-key="([^"]+)"/g,
  )];
  return [...new Set(activeParents.map((match) => match[1]))];
}

function insertProject(db, title) {
  return db
    .prepare(
      `INSERT INTO projects (title, slug, description, notes, status, project_type, patreon_url)
       VALUES (?, ?, '', '', 'tbd', 'images', NULL)`
    )
    .run(title, title.toLowerCase().replace(/\s+/g, '-')).lastInsertRowid;
}

function countProjects(db) {
  return db.prepare('SELECT COUNT(*) AS c FROM projects').get().c;
}

function backupActivityRecords(db) {
  return db.prepare(
    "SELECT level, kind, subsystem, event, context_json FROM application_logs WHERE event LIKE 'backup.%' ORDER BY id"
  ).all();
}

function createRejectingLogger() {
  return {
    info() { throw new Error('simulated activity logger failure'); },
    async record() { return false; },
  };
}

describe('settings — backup management HTTP', () => {
  let tmpDir;
  let appDataRoot;
  let databasePath;
  let projectsRoot;
  let db;
  let backupService;
  let maintenanceState;
  let app;
  let agent;
  let csrfToken;

  beforeEach(async () => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-bkp-http-'));
    appDataRoot = path.join(tmpDir, 'app');
    fs.mkdirSync(appDataRoot, { recursive: true });
    projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(projectsRoot, { recursive: true });
    databasePath = path.join(appDataRoot, 'creatorcrate.db');
    db = openTestDatabase(databasePath);
    backupService = createNativeRestoreDouble({ appDataRoot, databasePath, migrationsDir: MIGRATIONS_DIR });
    maintenanceState = { active: false };
    app = createApp(
      { appName: APP_NAME, db, projectsRoot },
      {
        backupService,
        hostedDatabase: backupService.hostedDatabase,
        maintenanceState,
        appDataRoot,
        databasePath,
        migrationsDir: MIGRATIONS_DIR,
        authConfig: AUTH_CONFIG,
        authSettings: AUTH_SETTINGS,
        autoScanIntervalMinutes: null,
      },
    );

    const auth = await authenticate(app);
    agent = auth.agent;
    csrfToken = auth.csrfToken;
  });

  afterEach(() => {
    maintenanceState.active = false;
    try { closeDatabase(db); } catch {}
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  // ─── Route reachability ────────────────────────────────────────────────────

  describe('route reachability', () => {
    it('GET /settings renders 200', async () => {
      const res = await agent.get('/settings').expect(200);
      expect(res.text).toContain('Settings');
    });

    it('GET /settings/backups renders 200', async () => {
      const res = await agent.get('/settings/backups').expect(200);
      expect(res.text).toContain('Backups');
    });

    it('reports Backups as unavailable and refuses a Restore in a graph without a worker', async () => {
      const alone = createApp({ appName: APP_NAME, db, projectsRoot }, { maintenanceState, appDataRoot, databasePath, authConfig: AUTH_CONFIG });
      const { agent: aloneAgent, csrfToken: aloneCsrf } = await authenticate(alone);
      const list = await aloneAgent.get('/settings/backups').expect(200);
      expect(list.text).toContain('The backups could not be listed right now');
      expect(list.text).not.toContain('No backups yet');
      const post = (url) => aloneAgent.post(url).type('form').send({ _csrf: aloneCsrf }).expect(302);
      expect((await post('/settings/backups')).headers.location).toBe('/settings/backups?notice=backup_failed');
      expect((await post('/settings/backups/creatorcrate-2026-01-01T000000Z.sqlite/restore')).headers.location)
        .toBe('/settings/backups?notice=restore_unavailable');
      expect(fs.existsSync(backupService.directory)).toBe(false);
      expect(db.open).toBe(true);
    });

    it('GET /settings/backups/:filename/restore returns 404 for an unknown backup', async () => {
      await agent.get('/settings/backups/creatorcrate-2026-01-01T000000Z.sqlite/restore')
        .expect(404);
    });
  });

  // ─── Deployment-controlled overview ───────────────────────────────────────

  describe('deployment-controlled overview', () => {
    it('shows automatic scanning as Off and preserves existing deployment values', async () => {
      const res = await agent.get('/settings').expect(200);

      expect(res.text).toContain('Deployment-controlled');
      expect(res.text).toContain('auto_scan_interval_minutes');
      expect(res.text).toContain('>Off</span>');
      expect(res.text).not.toContain('Last scan');
      expect(res.text).not.toContain('Next scan');
      expect(res.text).toContain('projects_root');
      expect(res.text).toContain(renderedPath(projectsRoot));
      expect(res.text).toContain('database_path');
      expect(res.text).toContain(renderedPath(databasePath));
      expect(res.text).toContain('trust_proxy');
      expect(res.text).toContain('hsts_enabled');
      expect(res.text).not.toContain(
        'These values are set by the deployment environment and cannot be changed from this page.'
      );
    });

    it('shows the configured automatic scan interval when enabled', async () => {
      const configuredApp = createApp(
        { appName: APP_NAME, db, projectsRoot },
        {
          backupService,
          maintenanceState,
          appDataRoot,
          databasePath,
          migrationsDir: MIGRATIONS_DIR,
          authConfig: AUTH_CONFIG,
          authSettings: AUTH_SETTINGS,
          autoScanIntervalMinutes: 15,
        },
      );
      const configuredAuth = await authenticate(configuredApp);
      const res = await configuredAuth.agent.get('/settings').expect(200);

      expect(res.text).toContain('auto_scan_interval_minutes');
      expect(res.text).toContain('15 minutes');
      expect(res.text).toContain('Last scan');
      expect(res.text).toContain('Next scan');
      expect(res.text.match(/>Not yet<\/span>/g)).toHaveLength(2);
    });

    it('renders persisted automatic scan timestamps when enabled', async () => {
      const configuredApp = createApp(
        { appName: APP_NAME, db, projectsRoot },
        {
          backupService,
          maintenanceState,
          appDataRoot,
          databasePath,
          migrationsDir: MIGRATIONS_DIR,
          authConfig: AUTH_CONFIG,
          authSettings: AUTH_SETTINGS,
          autoScanIntervalMinutes: 15,
        },
      );
      const lastScan = new Date(2026, 0, 1, 13, 5);
      const nextScan = new Date(2026, 0, 1, 14, 30);
      configuredApp.locals.appMetaRepository.setValue(
        AUTO_SCAN_LAST_COMPLETED_AT_KEY,
        lastScan.toISOString(),
      );
      configuredApp.locals.appMetaRepository.setValue(
        AUTO_SCAN_NEXT_SCHEDULED_AT_KEY,
        nextScan.toISOString(),
      );

      const configuredAuth = await authenticate(configuredApp);
      const res = await configuredAuth.agent.get('/settings').expect(200);

      expect(res.text).toContain('Last scan');
      expect(res.text).toContain(`${formatLocalDate(lastScan)} ${formatLocalTime(lastScan)}`);
      expect(res.text).toContain('Next scan');
      expect(res.text).toContain(`${formatLocalDate(nextScan)} ${formatLocalTime(nextScan)}`);

      savedSettingsOf(db).setClockFormat('12h');
      const twelveHour = await configuredAuth.agent.get('/settings').expect(200);
      expect(twelveHour.text).toContain(`${formatLocalDate(lastScan)} 1:05 PM`);
      expect(twelveHour.text).toContain(`${formatLocalDate(nextScan)} 2:30 PM`);
      expect(configuredApp.locals.appMetaRepository.getValue(AUTO_SCAN_LAST_COMPLETED_AT_KEY)).toBe(lastScan.toISOString());
      expect(configuredApp.locals.appMetaRepository.getValue(AUTO_SCAN_NEXT_SCHEDULED_AT_KEY)).toBe(nextScan.toISOString());
    });
  });

  // ─── Navigation active state ───────────────────────────────────────────────

  describe('navigation active state', () => {
    it('Settings nav item is active on /settings', async () => {
      const res = await agent.get('/settings').expect(200);
      expect(activeNavKeys(res.text, 'settings-overview')).toContain('settings');
    });

    it('Settings nav item is active on /settings/backups', async () => {
      const res = await agent.get('/settings/backups').expect(200);
      expect(activeNavKeys(res.text, 'settings-backups')).toContain('settings');
    });

    it('Settings nav item is active on the restore confirmation page', async () => {
      const result = await backupService.createBackup(db);
      const res = await agent.get(`/settings/backups/${result.filename}/restore`)
        .expect(200);
      expect(activeNavKeys(res.text, 'settings-backups')).toContain('settings');
    });

    it('Projects and Releases are not active on settings pages', async () => {
      const res = await agent.get('/settings/backups').expect(200);
      expect(activeNavKeys(res.text, 'settings-backups')).not.toContain('projects');
      expect(activeNavKeys(res.text, 'settings-backups')).not.toContain('releases');
    });

    it('exactly one nav item is active on settings pages', async () => {
      const res = await agent.get('/settings/backups').expect(200);
      expect(activeNavKeys(res.text, 'settings-backups')).toHaveLength(1);
    });

    it('settings nav renders in the shell alongside other destinations', async () => {
      const res = await agent.get('/settings').expect(200);
      expect(navHrefs(res.text)).toContain('/settings');
      expect(navHrefs(res.text)).toContain('/projects');
      expect(navHrefs(res.text)).toContain('/releases');
    });
  });

  // ─── Single <h1> invariant ─────────────────────────────────────────────────

  describe('accessibility — single <h1>', () => {
    it('GET /settings has exactly one <h1>', async () => {
      const res = await agent.get('/settings').expect(200);
      expect(countH1(res.text)).toBe(1);
    });

    it('GET /settings/backups has exactly one <h1>', async () => {
      const res = await agent.get('/settings/backups').expect(200);
      expect(countH1(res.text)).toBe(1);
    });

    it('restore confirmation page has exactly one <h1>', async () => {
      const result = await backupService.createBackup(db);
      const res = await agent.get(`/settings/backups/${result.filename}/restore`)
        .expect(200);
      expect(countH1(res.text)).toBe(1);
    });
  });

  // ─── Backup list display ───────────────────────────────────────────────────

  describe('backup list', () => {
    it('shows empty state when no backups exist', async () => {
      const res = await agent.get('/settings/backups').expect(200);
      expect(res.text).toContain('No backups');
    });

    it('shows the backup filename after creation', async () => {
      const result = await backupService.createBackup(db);
      const res = await agent.get('/settings/backups').expect(200);
      expect(res.text).toContain(result.filename);
    });

    it('formats backup creation clocks on list and confirmation pages without changing backup metadata', async () => {
      const result = await backupService.createBackup(db);
      const recorded = new Date('2026-08-02T13:05:42.123Z');
      fs.utimesSync(path.join(backupService.directory, result.filename), recorded, recorded);
      const backup = await backupService.findBackup(result.filename);
      expect(backup.createdAt).toBe(recorded.toISOString());
      const pages = [
        '/settings/backups',
        `/settings/backups/${result.filename}/restore`,
        `/settings/backups/${result.filename}/delete`,
      ];
      for (const page of pages) {
        expect((await agent.get(page).expect(200)).text).toContain(recorded.toISOString());
      }
      const relativeBefore = (await agent.get('/settings').expect(200)).text
        .match(/<span class="settings-stat-label">Latest backup<\/span>\s*<span class="settings-stat-value">([^<]+)<\/span>/)?.[1];
      expect(relativeBefore).toBeTruthy();
      savedSettingsOf(db).setClockFormat('12h');
      for (const page of pages) {
        const html = (await agent.get(page).expect(200)).text;
        expect(html).toContain('2026-08-02T1:05:42.123 PM Z');
        expect(html).toContain(result.filename);
      }
      expect((await backupService.findBackup(result.filename)).createdAt)
        .toBe(recorded.toISOString());
      expect((await agent.get('/settings').expect(200)).text).toContain(
        `<span class="settings-stat-value">${relativeBefore}</span>`,
      );
    });

    it('renders the backup list in the Settings table surface', async () => {
      await backupService.createBackup(db);
      const res = await agent.get('/settings/backups').expect(200);

      expect(res.text).toContain('class="settings-section backups-results-section"');
      expect(res.text).toContain('id="backups-results-heading">Existing backups</h2>');
      expect(res.text).toContain('class="table-scroll backups-table-scroll"');
      expect(res.text).toContain('class="data-table backups-table"');
    });

    it('does not render absolute filesystem paths', async () => {
      await backupService.createBackup(db);
      const res = await agent.get('/settings/backups').expect(200);
      expect(res.text).not.toContain(appDataRoot);
      expect(res.text).not.toContain(databasePath);
      // No drive-letter absolute path either
      expect(res.text).not.toMatch(/[A-Za-z]:[/\\]/);
    });

    it('explains that backups cover the application database', async () => {
      const res = await agent.get('/settings/backups').expect(200);
      expect(res.text).toContain("Backups save CreatorCrate's database");
    });

    it('states that project files are not included', async () => {
      const res = await agent.get('/settings/backups').expect(200);
      expect(res.text).toContain('Project files and media stored under <code>PROJECTS_ROOT</code> are not included in backups');
    });
  });

  // ─── Verification ──────────────────────────────────────────────────────────

  describe('POST /settings/backups/:filename/verify', () => {
    const statusOf = async (filename) => (await agent.get('/settings/backups').expect(200)).text
      .match(new RegExp(`data-backup-filename="${filename}"[\\s\\S]*?status-badge--\\w+">([^<]+)<`))[1];

    it('shows a Backup as verified only once someone verified it, and no more once its file changed', async () => {
      const { filename } = await backupService.createBackup(db);
      expect(await statusOf(filename)).toBe('Not verified');
      const res = await agent.post(`/settings/backups/${filename}/verify`).type('form').send({ _csrf: csrfToken }).expect(302);
      expect(res.headers.location).toBe('/settings/backups?notice=backup_verified');
      expect(await statusOf(filename)).toBe('Verified');
      expect((await agent.get('/settings').expect(200)).text).toContain('1 of 1 verified');

      const file = path.join(backupService.directory, filename);
      fs.writeFileSync(file, 'not a database');
      fs.utimesSync(file, new Date(0), new Date(0));
      expect(await statusOf(filename)).toBe('Not verified');
      const failed = await agent.post(`/settings/backups/${filename}/verify`).type('form').send({ _csrf: csrfToken }).expect(302);
      expect(failed.headers.location).toBe('/settings/backups?notice=backup_verify_failed');
      expect(await statusOf(filename)).toBe('Failed');
      // It can still be deleted.
      await agent.post(`/settings/backups/${filename}/delete`).type('form').send({ _csrf: csrfToken }).expect(302);
      expect(fs.existsSync(file)).toBe(false);
    });

    it('requires the session and its CSRF token, and never verifies on a GET', async () => {
      const { filename } = await backupService.createBackup(db);
      const verify = vi.spyOn(backupService, 'verifyBackup');
      await agent.post(`/settings/backups/${filename}/verify`).type('form').send({}).expect(403);
      await agent.post(`/settings/backups/${filename}/verify`).type('form').send({ _csrf: 'forged' }).expect(403);
      const anonymous = await request(app).post(`/settings/backups/${filename}/verify`).type('form').send({ _csrf: csrfToken });
      expect([302, 303, 401, 403]).toContain(anonymous.status);
      expect(anonymous.headers.location ?? '').not.toContain('notice=');
      await agent.get(`/settings/backups/${filename}/verify`).expect(404);
      expect(verify).not.toHaveBeenCalled();
    });

    it('never exposes internal exception text', async () => {
      const { filename } = await backupService.createBackup(db);
      const failing = vi.spyOn(backupService, 'verifyBackup').mockRejectedValue(new Error('EIO /secret/path'));
      const res = await agent.post(`/settings/backups/${filename}/verify`).set('Accept', 'application/json').type('form').send({ _csrf: csrfToken }).expect(503);
      expect(res.text).not.toContain('secret');
      expect(res.body).toMatchObject({ status: 'not_performed', notice: { variant: 'error' } });
      failing.mockRestore();
      const missing = await agent.post('/settings/backups/creatorcrate-2020-01-01T000000Z.sqlite/verify').type('form').send({ _csrf: csrfToken }).expect(302);
      expect(missing.headers.location).toBe('/settings/backups?notice=backup_verify_not_found');
    });

    it('answers an error it did not expect, and an ending it does not know', async () => {
      const verify = vi.spyOn(backupService, 'verifyBackup');
      const post = () => agent.post('/settings/backups/creatorcrate-2026-01-01T000000Z.sqlite/verify')
        .set('Accept', 'application/json').type('form').send({ _csrf: csrfToken });
      // An answer that cannot be written as JSON fails after the verification.
      verify.mockResolvedValueOnce({ status: 'verified', completedAt: 1n });
      const failed = await post().expect(500);
      expect(failed.text).not.toContain('BigInt');
      // Names every object inherits are no known endings.
      for (const ending of ['constructor', '__proto__', 'toString', 'other']) {
        verify.mockRejectedValueOnce(new NativeBackupError(ending, 'internal'));
        const res = await post().expect(503);
        expect(res.body).toMatchObject({ status: ending, notice: { text: expect.stringMatching(/could not be confirmed/) } });
      }
      await agent.get('/settings/backups').expect(200);
    });

    it('gives the page the same Verifying status that a listed row has', async () => {
      const { filename } = await backupService.createBackup(db);
      const listed = await backupService.listBackupPage();
      vi.spyOn(backupService, 'listBackupPage').mockResolvedValue({
        ...listed,
        backups: listed.backups.map((backup) => ({ ...backup, verification: { status: 'verifying', completedAt: null } })),
      });
      const { text } = await agent.get('/settings/backups').expect(200);
      const template = /<template data-backup-verifying-status>([\s\S]*?)<\/template>/.exec(text)[1].trim();
      const row = new RegExp(`data-backup-filename="${filename}"[\\s\\S]*?<td data-backup-verification-status>([\\s\\S]*?)</td>`).exec(text)[1].trim();
      expect(template).toContain('>Verifying<');
      expect(row).toBe(template);
    });
  });

  describe('failure reasons', () => {
    const REASON = 'Backup failed the SQLite integrity check.';
    const pages = (filename) => ['delete', 'restore'].map((page) => `/settings/backups/${filename}/${page}`);

    it('shows why a Backup failed on its confirmation pages only, and only while it is Failed', async () => {
      const { filename } = await backupService.createBackup(db);
      const verify = () => agent.post(`/settings/backups/${filename}/verify`).type('form').send({ _csrf: csrfToken }).expect(302);
      const expectNoReasons = async () => {
        for (const url of pages(filename)) {
          const { text } = await agent.get(url).expect(200);
          expect(text).not.toContain('Failure reasons');
          expect(text).not.toContain('backup-verification-errors');
        }
      };
      await expectNoReasons();
      await verify();
      await expectNoReasons();

      fs.writeFileSync(path.join(backupService.directory, filename), 'not a database');
      await verify();
      for (const url of pages(filename)) {
        const { text } = await agent.get(url).expect(200);
        expect(text).toMatch(/status-badge--error">Failed<[\s\S]*?Checked \d{4}-/);
        expect(text).toMatch(new RegExp(`<dt>Failure reasons</dt>\\s*<dd>\\s*<ul class="backup-verification-errors">\\s*<li>${REASON}</li>\\s*</ul>`));
      }
      expect((await agent.get('/settings/backups').expect(200)).text).not.toContain(REASON);
    });

    it('lists every reason, escaped', async () => {
      const { filename } = await backupService.createBackup(db);
      const found = await backupService.findBackup(filename);
      vi.spyOn(backupService, 'findBackup').mockResolvedValue({
        ...found,
        verification: { status: 'failed', completedAt: '2026-01-02T03:04:05.000Z', errors: [REASON, '<img src=x onerror="alert(1)">'] },
      });
      for (const url of pages(filename)) {
        const { text } = await agent.get(url).expect(200);
        expect(text).toContain(`<li>${REASON}</li><li>&lt;img src=x onerror=&quot;alert(1)&quot;&gt;</li>`);
        expect(text).not.toContain('<img src=x');
      }
    });
  });

  // ─── Create Backup POST ────────────────────────────────────────────────────

  describe('POST /settings/backups — create backup', () => {
    it('creates a backup file and redirects with success notice', async () => {
      const res = await agent.post('/settings/backups').type('form').send({ _csrf: csrfToken }).expect(302);
      expect(res.headers.location).toBe('/settings/backups?notice=backup_created');

      const backupDir = backupService.directory;
      const files = fs.readdirSync(backupDir);
      expect(files).toHaveLength(1);
      expect(files[0]).toMatch(/^creatorcrate-.*\.sqlite$/);
      expect(backupActivityRecords(db)).toEqual([
        {
          level: 'info',
          kind: 'activity',
          subsystem: 'settings',
          event: 'backup.created',
          context_json: '{}',
        },
      ]);
    });

    it('shows success notice on the list page after creation', async () => {
      await agent.post('/settings/backups').type('form').send({ _csrf: csrfToken }).expect(302);
      const res = await agent.get('/settings/backups?notice=backup_created')
        .expect(200);
      expect(res.text).toContain('Backup created successfully');
    });

    it('redirects with failure notice when backup service throws', async () => {
      const stubbedService = {
        ...backupService,
        createBackup: async () => { throw new Error('simulated'); },
      };
      const appWithStub = createApp(
        { appName: APP_NAME, db, projectsRoot },
        { backupService: stubbedService, maintenanceState, appDataRoot, databasePath, authConfig: AUTH_CONFIG }
      );
      const { agent: stubAgent, csrfToken: stubCsrf } = await authenticate(appWithStub);
      const res = await stubAgent.post('/settings/backups').type('form').send({ _csrf: stubCsrf }).expect(302);
      expect(res.headers.location).toBe('/settings/backups?notice=backup_failed');
      expect(backupActivityRecords(db)).toEqual([]);
    });

    it('does not expose internal exception text on backup failure', async () => {
      const stubbedService = {
        ...backupService,
        createBackup: async () => { throw new Error('SECRET_INTERNAL_ERROR_XYZ'); },
      };
      const appWithStub = createApp(
        { appName: APP_NAME, db, projectsRoot },
        { backupService: stubbedService, maintenanceState, appDataRoot, databasePath, authConfig: AUTH_CONFIG }
      );
      const { agent: stubAgent, csrfToken: stubCsrf } = await authenticate(appWithStub);
      await stubAgent.post('/settings/backups').type('form').send({ _csrf: stubCsrf }).expect(302);
      const res = await stubAgent
        .get('/settings/backups?notice=backup_failed')
        .expect(200);
      expect(res.text).not.toContain('SECRET_INTERNAL_ERROR_XYZ');
    });

    it('preserves a successful backup when activity logging fails', async () => {
      const appWithRejectingLogger = createApp(
        { appName: APP_NAME, db, projectsRoot },
        {
          backupService,
          maintenanceState,
          appDataRoot,
          databasePath,
          authConfig: AUTH_CONFIG,
          applicationLogger: createRejectingLogger(),
        }
      );
      const { agent: rejectingAgent, csrfToken: rejectingCsrf } = await authenticate(appWithRejectingLogger);

      const res = await rejectingAgent.post('/settings/backups').type('form').send({ _csrf: rejectingCsrf }).expect(302);
      expect(res.headers.location).toBe('/settings/backups?notice=backup_created');
      expect(backupService.filenames()).toHaveLength(1);
    });
  });

  // ─── Restore GET never mutates ─────────────────────────────────────────────

  describe('restore GET never mutates', () => {
    it('visiting the restore confirmation does not create or delete backup files', async () => {
      const result = await backupService.createBackup(db);
      const backupDir = backupService.directory;
      const before = fs.readdirSync(backupDir).sort();

      await agent.get(`/settings/backups/${result.filename}/restore`)
        .expect(200);

      const after = fs.readdirSync(backupDir).sort();
      expect(after).toEqual(before);
    });

    it('restore confirmation shows the backup filename and metadata', async () => {
      const result = await backupService.createBackup(db);
      const res = await agent.get(`/settings/backups/${result.filename}/restore`)
        .expect(200);
      expect(res.text).toContain(result.filename);
    });

    it('restore confirmation page contains a POST form and a Cancel link', async () => {
      const result = await backupService.createBackup(db);
      const res = await agent.get(`/settings/backups/${result.filename}/restore`)
        .expect(200);
      expect(res.text).toContain('method="post"');
      expect(res.text).toContain('href="/settings/backups"');
      expect(res.text).toContain(`<form method="post" action="/settings/backups/${result.filename}/restore">`);
      expect(res.text.match(/>Cancel<\/a>/g)).toHaveLength(1);
      expect(res.text).toMatch(/<div class="form-actions">\s*<button type="submit" class="button button-danger">[^<]+<\/button>\s*<a class="button button-secondary" href="\/settings\/backups">Cancel<\/a>/);
      expect(res.text).not.toContain('<header class="page-heading">');
      expect(res.text).toContain(`name="_csrf"`);
    });
  });

  // ─── Restore POST — filename validation ───────────────────────────────────

  describe('restore POST — filename rejection', () => {
    it('redirects with failure notice for a non-existent managed filename', async () => {
      const res = await agent.post('/settings/backups/creatorcrate-2026-01-01T000000Z.sqlite/restore')
        .type('form').send({ _csrf: csrfToken })
        .expect(302);
      expect(res.headers.location).toBe('/settings/backups?notice=restore_failed');
      expect(backupActivityRecords(db).filter(({ event }) => event === 'backup.restored')).toEqual([]);
    });

    it('redirects with failure notice for an unmanaged filename pattern', async () => {
      const res = await agent.post('/settings/backups/definitely-not-managed.db/restore')
        .type('form').send({ _csrf: csrfToken })
        .expect(302);
      expect(res.headers.location).toBe('/settings/backups?notice=restore_failed');
    });
  });

  // ─── Restore POST — valid restore ─────────────────────────────────────────

  describe('restore POST — valid restore', () => {
    it('calls onDatabaseReplaced with the new handle and redirects to success', async () => {
      const result = await backupService.createBackup(db);
      let replacedDb = null;

      const appWithReplace = createApp(
        { appName: APP_NAME, db, projectsRoot },
        {
          backupService,
          hostedDatabase: backupService.hostedDatabase,
          maintenanceState,
          appDataRoot,
          databasePath,
          onDatabaseReplaced: (newDb) => { replacedDb = newDb; },
          authConfig: AUTH_CONFIG,
        }
      );

      const { agent: replaceAgent, csrfToken: replaceCsrf } = await authenticate(appWithReplace);
      const res = await replaceAgent
        .post(`/settings/backups/${result.filename}/restore`)
        .type('form').send({ _csrf: replaceCsrf })
        .expect(302);
      expect(res.headers.location).toBe('/settings/backups?notice=restore_success');
      expect(replacedDb).not.toBeNull();

      // The restored db is open; close it to avoid a resource leak.
      if (replacedDb) { try { replacedDb.close(); } catch {} }
    });

    it('shows the success notice on the backup list', async () => {
      const res = await agent.get('/settings/backups?notice=restore_success').expect(200);
      expect(res.text).toContain('Database restored from the selected backup');
    });

    it('leaves maintenance mode after a successful restore', async () => {
      const result = await backupService.createBackup(db);
      // Close the restored db handle so Windows can delete the tmpDir in afterEach.
      const appWithClose = createApp(
        { appName: APP_NAME, db, projectsRoot },
        {
          backupService,
          hostedDatabase: backupService.hostedDatabase,
          maintenanceState,
          appDataRoot,
          databasePath,
          onDatabaseReplaced: (newDb) => { try { newDb.close(); } catch {} },
          authConfig: AUTH_CONFIG,
        }
      );

      const { agent: closeAgent, csrfToken: closeCsrf } = await authenticate(appWithClose);
      await closeAgent
        .post(`/settings/backups/${result.filename}/restore`)
        .type('form').send({ _csrf: closeCsrf })
        .expect(302);

      expect(maintenanceState.active).toBe(false);
    });

    it('preserves a successful restore when activity logging fails after replacement', async () => {
      const result = await backupService.createBackup(db);
      let replacedDb = null;
      const appWithRejectingLogger = createApp(
        { appName: APP_NAME, db, projectsRoot },
        {
          backupService,
          hostedDatabase: backupService.hostedDatabase,
          maintenanceState,
          appDataRoot,
          databasePath,
          onDatabaseReplaced: (newDb) => { replacedDb = newDb; },
          authConfig: AUTH_CONFIG,
          applicationLogger: createRejectingLogger(),
          recordUnderMaintenance: async () => { throw new Error('simulated activity logger failure'); },
        }
      );
      const { agent: rejectingAgent, csrfToken: rejectingCsrf } = await authenticate(appWithRejectingLogger);

      const res = await rejectingAgent
        .post(`/settings/backups/${result.filename}/restore`)
        .type('form').send({ _csrf: rejectingCsrf })
        .expect(302);
      expect(res.headers.location).toBe('/settings/backups?notice=restore_success');
      expect(replacedDb).not.toBeNull();
      try { replacedDb?.close(); } catch {}
    });
  });

  // ─── Restore POST — refusals of the native worker ─────────────────────────

  describe('restore POST — native refusals', () => {
    const UNSETTLED = 'There are unsettled recovery records that this backup does not contain in their current state.';
    let adopted;

    async function restoreRefused(service) {
      const backup = await backupService.createBackup(db);
      const projectId = insertProject(db, 'Kept by the refusal');
      adopted = null;
      const refusing = createApp(
        { appName: APP_NAME, db, projectsRoot },
        {
          backupService: { ...backupService, ...service },
          hostedDatabase: backupService.hostedDatabase,
          maintenanceState,
          appDataRoot,
          databasePath,
          onDatabaseReplaced: (attached) => { adopted = attached; },
          authConfig: AUTH_CONFIG,
        },
      );
      const session = await authenticate(refusing);
      const response = await session.agent.post(`/settings/backups/${backup.filename}/restore`)
        .type('form').send({ _csrf: session.csrfToken }).expect(302);
      const serving = adopted ?? db;
      expect(serving.prepare('SELECT title FROM projects WHERE id = ?').pluck().get(projectId)).toBe('Kept by the refusal');
      expect(backupActivityRecords(serving).filter(({ event }) => event === 'backup.restored')).toEqual([]);
      expect(maintenanceState.active).toBe(false);
      expect(fs.existsSync(`${databasePath}.restoring`)).toBe(false);
      return response.headers.location;
    }
    const refusedPreparation = (refusal) => ({
      prepareRestore: async () => ({ operation: 'restore_prepare', outcome: 'refused', refusal, detail: 'SECRET_WORKER_DETAIL' }),
    });
    // A refused installation retires the preparation and serves the original.
    const refusedInstallation = (outcome, refusal) => ({
      installRestore: async (token) => {
        const original = openDatabase(databasePath);
        const generation = readCreationGeneration(original);
        closeDatabase(original);
        await backupService.discardRestore({ token });
        return { operation: 'restore_install', outcome, refusal, generation };
      },
    });
    afterEach(() => { if (adopted?.open) closeDatabase(adopted); });

    it('explains unsettled recovery records the backup omits, and where to resolve them', async () => {
      expect(await restoreRefused(refusedPreparation('unsettled_omitted'))).toBe('/settings/backups?notice=restore_unsettled_recovery');
      const page = await agent.get('/settings/backups?notice=restore_unsettled_recovery').expect(200);
      expect(page.text).toContain('the database was left unchanged');
      expect(page.text).toContain(UNSETTLED);
      expect(page.text).toContain('Resolve them in Recovery Details on the Assets page of each affected project, then restore this backup again.');
      expect(page.text).not.toContain('unsettled_omitted');
    });

    it('explains them as well when only the installation found them', async () => {
      expect(await restoreRefused(refusedInstallation('refused', 'unsettled_omitted'))).toBe('/settings/backups?notice=restore_unsettled_recovery');
      expect(adopted).not.toBeNull();
    });

    it.each([
      ['invalid', 'restore_failed'], ['not_found', 'restore_failed'], ['other_workspace', 'restore_failed'],
      ['historical_conflict', 'restore_failed'], ['retained_missing', 'restore_failed'], ['workspace_inaccessible', 'restore_failed'],
      ['busy', 'restore_conflict'], ['preparation_held', 'restore_conflict'], ['unsupported', 'restore_unavailable'],
    ])('keeps the notice of a preparation refused as %s', async (refusal, notice) => {
      expect(await restoreRefused(refusedPreparation(refusal))).toBe(`/settings/backups?notice=${notice}`);
      const page = await agent.get(`/settings/backups?notice=${notice}`).expect(200);
      expect(page.text).not.toContain(UNSETTLED);
    });

    it.each([
      ['refused', 'conflict', 'restore_conflict'], ['refused', 'frontend_open', 'restore_conflict'],
      ['refused', 'historical_conflict', 'restore_failed'], ['recovered', null, 'restore_failed'],
    ])('keeps the notice of an installation %s as %s', async (outcome, refusal, notice) => {
      expect(await restoreRefused(refusedInstallation(outcome, refusal))).toBe(`/settings/backups?notice=${notice}`);
    });
  });

  // ─── Restore POST — concurrent restore prevention ─────────────────────────

  describe('restore POST — concurrent restore prevention', () => {
    it('transfers a live Apply reservation into its queued job and unblocks restore after terminal completion', async () => {
      const projectId = Number(insertProject(db, 'Reservation transfer'));
      const backup = await backupService.createBackup(db);
      const coordinator = createProjectOperationCoordinator();
      const processingJobService = createProcessingJobService({ projectOperationCoordinator: coordinator });
      const reserveSubmission = vi.spyOn(processingJobService, 'reserveSubmission');
      const enqueue = vi.spyOn(processingJobService, 'enqueue');
      let beginPlanning;
      let releasePlanning;
      const planningStarted = new Promise((resolve) => { beginPlanning = resolve; });
      const planningGate = new Promise((resolve) => { releasePlanning = resolve; });
      const assetProcessingPlanner = {
        planConvert: vi.fn(() => {
          beginPlanning();
          return planningGate;
        }),
      };
      let beginExecution;
      let releaseExecution;
      const executionStarted = new Promise((resolve) => { beginExecution = resolve; });
      const executionGate = new Promise((resolve) => { releaseExecution = resolve; });
      const convertAssets = vi.fn(async (_id, _assetIds, _options, updateProgress) => {
        updateProgress({ completed: 0, total: 1 });
        beginExecution();
        await executionGate;
        updateProgress({ completed: 1, total: 1 });
        return { changedCount: 1 };
      });
      const installRestore = vi.spyOn(backupService, 'installRestore');
      let adopted = null;
      const onDatabaseReplaced = vi.fn((attached) => { adopted = attached; });
      const appWithLiveApply = createApp(
        { appName: APP_NAME, db, projectsRoot },
        {
          backupService,
          hostedDatabase: backupService.hostedDatabase,
          maintenanceState: { active: false },
          processingJobService,
          projectOperationCoordinator: coordinator,
          assetProcessingPlanner,
          alreadyCoordinatedProcessingExecutor: { convertAssets },
          onDatabaseReplaced,
          appDataRoot,
          databasePath,
          authConfig: AUTH_CONFIG,
          authSettings: AUTH_SETTINGS,
          autoScanIntervalMinutes: null,
        },
      );
      const { agent: liveAgent, csrfToken: liveCsrf } = await authenticate(appWithLiveApply);
      const applyPromise = new Promise((resolve, reject) => {
        liveAgent
          .post(`/projects/${projectId}/assets/processing/convert/apply`)
          .set('x-csrf-token', liveCsrf)
          .send({
            scope: { type: 'selected', assetIds: [9] },
            options: { format: 'webp', quality: 85, originalHandling: 'keep' },
          })
          .end((error, response) => (error ? reject(error) : resolve(response)));
      });

      await planningStarted;
      expect(processingJobService.hasActiveJobs()).toBe(true);

      const blockedRestore = await liveAgent
        .post(`/settings/backups/${backup.filename}/restore`)
        .type('form').send({ _csrf: liveCsrf })
        .expect(302);
      expect(blockedRestore.headers.location).toBe('/settings/backups?notice=restore_conflict');
      expect(installRestore).not.toHaveBeenCalled();
      expect(db.open).toBe(true);
      expect(onDatabaseReplaced).not.toHaveBeenCalled();

      releasePlanning({
        scope: { type: 'selected', assetIds: [9] },
        options: { format: 'webp', quality: 85, originalHandling: 'keep' },
        assetIds: [9],
        items: [],
      });

      const applied = await applyPromise;
      expect(applied.status).toBe(202);
      const reservation = reserveSubmission.mock.results[0].value;
      expect(enqueue).toHaveBeenCalledWith(expect.objectContaining({ projectId, reservation }));
      expect(processingJobService.getJob(applied.body.jobId)?.state).toMatch(/queued|running/);
      expect(processingJobService.hasActiveJobs()).toBe(true);

      await executionStarted;
      expect(processingJobService.getJob(applied.body.jobId)?.state).toBe('running');
      expect(processingJobService.hasActiveJobs()).toBe(true);

      releaseExecution();
      for (let index = 0; index < 12 && processingJobService.hasActiveJobs(); index += 1) {
        await Promise.resolve();
      }

      expect(processingJobService.getJob(applied.body.jobId)?.state).toBe('succeeded');
      expect(processingJobService.hasActiveJobs()).toBe(false);

      const allowedRestore = await liveAgent
        .post(`/settings/backups/${backup.filename}/restore`)
        .type('form').send({ _csrf: liveCsrf })
        .expect(302);
      expect(allowedRestore.headers.location).toBe('/settings/backups?notice=restore_success');
      expect(installRestore).toHaveBeenCalledOnce();
      expect(onDatabaseReplaced).toHaveBeenCalledWith(adopted, expect.objectContaining({ release: expect.any(Function) }));
      expect(db.open).toBe(false);
      closeDatabase(adopted);
    });

    it('redirects with restore_conflict before mutation when processing work or a pending Apply submission is active', async () => {
      const result = await backupService.createBackup(db);
      let restoreCalls = 0;
      let replacementCalls = 0;
      const stubbedService = {
        ...backupService,
        installRestore: async () => {
          restoreCalls += 1;
          throw new Error('restore should not start while processing jobs are active');
        },
      };
      const activeProcessingJobService = createProcessingJobService({
        projectOperationCoordinator: { runAsync: () => Promise.resolve() },
      });
      const pendingSubmission = activeProcessingJobService.reserveSubmission(1);
      expect(activeProcessingJobService.hasActiveJobs()).toBe(true);
      const appWithActiveJob = createApp(
        { appName: APP_NAME, db, projectsRoot },
        {
          backupService: stubbedService,
          hostedDatabase: backupService.hostedDatabase,
          maintenanceState: { active: false },
          processingJobService: activeProcessingJobService,
          onDatabaseReplaced: () => { replacementCalls += 1; },
          appDataRoot,
          databasePath,
          authConfig: AUTH_CONFIG,
        }
      );

      const { agent: activeJobAgent, csrfToken: activeJobCsrf } = await authenticate(appWithActiveJob);
      const res = await activeJobAgent
        .post(`/settings/backups/${result.filename}/restore`)
        .type('form').send({ _csrf: activeJobCsrf })
        .expect(302);

      expect(res.headers.location).toBe('/settings/backups?notice=restore_conflict');
      expect(restoreCalls).toBe(0);
      expect(replacementCalls).toBe(0);
      expect(pendingSubmission.release()).toBe(true);
    });

    it('returns 503 when maintenanceState.active is already true (another restore is running)', async () => {
      // When maintenance is already active the maintenance middleware intercepts
      // every non-health, non-static request before it reaches any route handler.
      // The restore POST is not exempt, so it gets a 503, not the redirect_conflict
      // that the handler would produce. This is correct: the operator knows not to
      // submit a second restore when the app is already in maintenance mode.
      const result = await backupService.createBackup(db);
      const activeState = { active: false };
      const appWithActive = createApp(
        { appName: APP_NAME, db, projectsRoot },
        { backupService, maintenanceState: activeState, appDataRoot, databasePath, authConfig: AUTH_CONFIG }
      );

      // Authenticate before maintenance goes active: the maintenance gate
      // intercepts every non-health, non-static request (including /login),
      // so an operator's session must already exist before the flag flips.
      const { agent: activeAgent, csrfToken: activeCsrf } = await authenticate(appWithActive);
      activeState.active = true;
      await activeAgent
        .post(`/settings/backups/${result.filename}/restore`)
        .type('form').send({ _csrf: activeCsrf })
        .expect(503);
      activeState.active = false;
    });
  });

  // ─── Delete GET never mutates ──────────────────────────────────────────────

  describe('delete GET never mutates', () => {
    it('visiting the delete confirmation does not delete backup files', async () => {
      const result = await backupService.createBackup(db);
      const backupDir = backupService.directory;
      const before = fs.readdirSync(backupDir).sort();

      await agent.get(`/settings/backups/${result.filename}/delete`)
        .expect(200);

      const after = fs.readdirSync(backupDir).sort();
      expect(after).toEqual(before);
    });

    it('delete confirmation shows the backup filename', async () => {
      const result = await backupService.createBackup(db);
      const res = await agent.get(`/settings/backups/${result.filename}/delete`)
        .expect(200);
      expect(res.text).toContain(result.filename);
    });

    it('delete confirmation page contains a POST form and a Cancel link', async () => {
      const result = await backupService.createBackup(db);
      const res = await agent.get(`/settings/backups/${result.filename}/delete`)
        .expect(200);
      expect(res.text).toContain('method="post"');
      expect(res.text).toContain('href="/settings/backups"');
      expect(res.text).toContain(`<form method="post" action="/settings/backups/${result.filename}/delete">`);
      expect(res.text.match(/>Cancel<\/a>/g)).toHaveLength(1);
      expect(res.text).toMatch(/<div class="form-actions">\s*<button type="submit" class="button button-danger">[^<]+<\/button>\s*<a class="button button-secondary" href="\/settings\/backups">Cancel<\/a>/);
      expect(res.text).not.toContain('<header class="page-heading">');
      expect(res.text).toContain(`name="_csrf"`);
    });

    it('returns 404 for an unknown backup', async () => {
      await agent.get('/settings/backups/creatorcrate-2026-01-01T000000Z.sqlite/delete')
        .expect(404);
    });
  });

  // ─── Delete POST ────────────────────────────────────────────────────────────

  describe('POST /settings/backups/:filename/delete', () => {
    it('deletes the backup file and redirects with success notice', async () => {
      const result = await backupService.createBackup(db);
      const backupDir = backupService.directory;

      const res = await agent.post(`/settings/backups/${result.filename}/delete`)
        .type('form').send({ _csrf: csrfToken })
        .expect(302);
      expect(res.headers.location).toBe('/settings/backups?notice=backup_deleted');
      expect(fs.readdirSync(backupDir)).toEqual([]);
      expect(backupActivityRecords(db)).toEqual([
        {
          level: 'info',
          kind: 'activity',
          subsystem: 'settings',
          event: 'backup.deleted',
          context_json: '{}',
        },
      ]);
    });

    it('shows success notice on the list page after deletion', async () => {
      const result = await backupService.createBackup(db);
      await agent.post(`/settings/backups/${result.filename}/delete`).type('form').send({ _csrf: csrfToken }).expect(302);
      const res = await agent.get('/settings/backups?notice=backup_deleted')
        .expect(200);
      expect(res.text).toContain('Backup deleted');
    });

    it('redirects with failure notice for a non-existent managed filename', async () => {
      const res = await agent.post('/settings/backups/creatorcrate-2026-01-01T000000Z.sqlite/delete')
        .type('form').send({ _csrf: csrfToken })
        .expect(302);
      expect(res.headers.location).toBe('/settings/backups?notice=delete_failed');
      expect(backupActivityRecords(db)).toEqual([]);
    });

    it('rejects traversal filenames without touching other backups', async () => {
      const result = await backupService.createBackup(db);
      const backupDir = backupService.directory;

      const res = await agent.post('/settings/backups/..%2F..%2Fetc%2Fpasswd/delete')
        .type('form').send({ _csrf: csrfToken })
        .expect(302);
      expect(res.headers.location).toBe('/settings/backups?notice=delete_failed');
      expect(fs.readdirSync(backupDir)).toEqual([result.filename]);
    });

    it('cannot delete a staging or rollback artifact', async () => {
      const backupDir = backupService.directory;
      fs.mkdirSync(backupDir, { recursive: true });
      const stagingName = 'creatorcrate-2026-07-29T192447Z.sqlite.staging';
      fs.writeFileSync(path.join(backupDir, stagingName), 'x');

      const res = await agent.post(`/settings/backups/${stagingName}/delete`)
        .type('form').send({ _csrf: csrfToken })
        .expect(302);
      expect(res.headers.location).toBe('/settings/backups?notice=delete_failed');
      expect(fs.existsSync(path.join(backupDir, stagingName))).toBe(true);
    });

    it('does not expose internal exception text on delete failure', async () => {
      const stubbedService = {
        ...backupService,
        deleteBackup: () => { throw new Error('SECRET_INTERNAL_ERROR_XYZ'); },
      };
      const appWithStub = createApp(
        { appName: APP_NAME, db, projectsRoot },
        { backupService: stubbedService, maintenanceState, appDataRoot, databasePath, authConfig: AUTH_CONFIG }
      );
      const { agent: stubAgent, csrfToken: stubCsrf } = await authenticate(appWithStub);
      await stubAgent
        .post('/settings/backups/creatorcrate-2026-01-01T000000Z.sqlite/delete')
        .type('form').send({ _csrf: stubCsrf })
        .expect(302);
      const res = await stubAgent
        .get('/settings/backups?notice=delete_failed')
        .expect(200);
      expect(res.text).not.toContain('SECRET_INTERNAL_ERROR_XYZ');
    });

    it('preserves a completed deletion when activity logging fails', async () => {
      const backup = await backupService.createBackup(db);
      const appWithRejectingLogger = createApp(
        { appName: APP_NAME, db, projectsRoot },
        {
          backupService,
          maintenanceState,
          appDataRoot,
          databasePath,
          authConfig: AUTH_CONFIG,
          applicationLogger: createRejectingLogger(),
        }
      );
      const { agent: rejectingAgent, csrfToken: rejectingCsrf } = await authenticate(appWithRejectingLogger);

      const res = await rejectingAgent
        .post(`/settings/backups/${backup.filename}/delete`)
        .type('form').send({ _csrf: rejectingCsrf })
        .expect(302);
      expect(res.headers.location).toBe('/settings/backups?notice=backup_deleted');
      expect(backupService.filenames()).toEqual([]);
    });
  });

  // ─── Backup list shows Delete action ───────────────────────────────────────

  describe('backup list delete action', () => {
    it('shows a Delete action for each listed backup', async () => {
      const result = await backupService.createBackup(db);
      const res = await agent.get('/settings/backups').expect(200);
      expect(res.text).toContain(`/settings/backups/${result.filename}/delete`);
    });
  });

  // ─── Maintenance 503 behavior ──────────────────────────────────────────────

  describe('maintenance 503 behavior', () => {
    it('returns 503 HTML for ordinary page requests while in maintenance', async () => {
      maintenanceState.active = true;
      const res = await agent.get('/projects').expect(503);
      expect(res.text).toContain('temporarily unavailable');
    });

    it('returns 503 for the dashboard while in maintenance', async () => {
      maintenanceState.active = true;
      await agent.get('/').expect(503);
    });

    it('accepts non-HTML requests with 503 JSON while in maintenance', async () => {
      maintenanceState.active = true;
      const res = await agent.get('/projects')
        .set('Accept', 'application/json')
        .expect(503);
      expect(res.body.status).toBe('error');
    });
  });

  // ─── Health during maintenance ─────────────────────────────────────────────

  describe('health during maintenance', () => {
    it('reports maintenance state as 503 JSON', async () => {
      maintenanceState.active = true;
      const res = await agent.get('/health').expect(503);
      expect(res.body.status).toBe('maintenance');
      expect(res.body.database).toBe('unavailable');
    });

    it('reports ok when not in maintenance', async () => {
      const res = await agent.get('/health').expect(200);
      expect(res.body.status).toBe('ok');
    });
  });

  // ─── Project files untouched ───────────────────────────────────────────────

  describe('project files untouched', () => {
    it('backup creation does not modify or delete files under projectsRoot', async () => {
      const sentinel = path.join(projectsRoot, 'sentinel.txt');
      fs.writeFileSync(sentinel, 'project-content');

      await backupService.createBackup(db);

      expect(fs.readFileSync(sentinel, 'utf8')).toBe('project-content');
    });
  });

  // ─── No-JavaScript forms ──────────────────────────────────────────────────

  describe('no-JavaScript forms', () => {
    it('Create Backup uses a plain HTML POST form with no onclick attributes', async () => {
      const res = await agent.get('/settings/backups').expect(200);
      expect(res.text).toContain('method="post"');
      expect(res.text).toContain('action="/settings/backups"');
      expect(res.text).not.toContain('onclick=');
    });

    it('Create Backup shows the Dashboard plus icon and keeps its accessible name', async () => {
      const res = await agent.get('/settings/backups').expect(200);
      const button = res.text.match(/<button type="submit" class="button button-primary dashboard-create-action">([\s\S]*?)<\/button>/);
      expect(button).not.toBeNull();
      expect(button[1]).toMatch(/^<span class="project-create-submit-icon" aria-hidden="true">\s*<svg[\s\S]*<\/svg>\s*<\/span>Create Backup$/);
      expect(button[1].match(/<svg/g)).toHaveLength(1);
    });

    it('explains backup scope, restore impact, and retention in the revised copy', async () => {
      const res = await agent.get('/settings/backups').expect(200);
      expect(res.text).toContain("<p>Backups save CreatorCrate's database, including projects, releases, and asset records. Restoring a backup replaces the current database, so database changes made since that backup will be lost.</p>");
      expect(res.text).toContain('<p>Project files and media stored under <code>PROJECTS_ROOT</code> are not included in backups and are not changed by a restore.</p>');
      expect(res.text).toContain('<p>After a successful backup, older managed backups exceeding <code>BACKUP_RETENTION_COUNT</code> are automatically deleted. The default is 10; set it to 0 to keep all backups. See the README for configuration details.</p>');
    });

    it('Restore form uses a plain HTML POST form with no onclick attributes', async () => {
      const result = await backupService.createBackup(db);
      const res = await agent.get(`/settings/backups/${result.filename}/restore`)
        .expect(200);
      expect(res.text).toContain('method="post"');
      expect(res.text).not.toContain('onclick=');
    });
  });
});
